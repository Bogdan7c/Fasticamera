//! Общая подписка на гироскоп: сцена читает то же кольцо, что стабилизатор и мост движения шумодава.
//!
//! # Зачем
//! Платформа выдаёт гироскоп монопольно: второй `start_gyro` отвечает `AlreadyRunning`. В режиме ВИДЕО подписку держит
//! стабилизатор (или шумодав), а кольцо спрятано внутри рендера. Вторая подписка для сцены означала бы, что сцена не
//! стартует никогда; а читать то, что рендер читает прямо сейчас, — единственный способ записать в сцену те же
//! показания, по которым стабилизатор считает кадры (FR76).
//!
//! # Как и чем не рискуем
//! Источник оборачивает настоящий [`MotionSource`] и помнит слабую ссылку на живую подписку.
//! * Обычные потребители (рендер) идут через [`MotionSource::start_gyro`] и получают РОВНО то, что раньше: настоящая
//!   подписка, второй запрос — отказ платформы `AlreadyRunning`. Пока сцена гироскоп не держит, поведение не
//!   меняется (тумблер «RAW Scene» выключен — всё как сегодня, E63).
//! * Сцена идёт через [`SceneGyroSource::start_scene_gyro`]: живая подписка (чья угодно) делится с ней, иначе
//!   открывается новая. Пока сцена держит гироскоп, обычные потребители тоже делят живую подписку: иначе стабилизатор,
//!   перезапустившись посреди сцены, получил бы `AlreadyRunning` от датчика, который держит сама сцена.
//! * Датчик выключается, когда уничтожен ПОСЛЕДНИЙ держатель. Остальные датчики проходят насквозь.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use shell_contract::gravity::GravitySubscription;
use shell_contract::motion::{
    GyroRequest, GyroSubscription, MotionRing, MotionSource, OrientationSubscription, SensorSourceError,
};

/// Гироскоп для сцены: подписка, которая делится с остальными потребителями.
pub trait SceneGyroSource: Send + Sync {
    /// Подписка на гироскоп, общая с уже идущими потребителями (кольцо одно); нет живой — открывается новая.
    fn start_scene_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError>;
}

/// Настоящая подписка: живёт, пока жив хоть один держатель.
struct SharedGyroLease {
    /// Под замком ради `Sync`: подписка держит `Box<dyn Send>`, а `Arc` между потоками требует `Send + Sync`.
    subscription: Mutex<GyroSubscription>,
}

impl SharedGyroLease {
    fn ring(&self) -> Arc<MotionRing> {
        let subscription = self.subscription.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(subscription.ring())
    }
}

/// Держатель подписки со стороны сцены: пока жив, обычные потребители тоже делят подписку.
struct SceneShare {
    _lease: Arc<SharedGyroLease>,
    scene_shares: Arc<AtomicUsize>,
}

impl Drop for SceneShare {
    fn drop(&mut self) {
        self.scene_shares.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Источник движения с общей подпиской на гироскоп.
pub struct SharedGyroSource {
    inner: Arc<dyn MotionSource>,
    live: Mutex<Weak<SharedGyroLease>>,
    /// Сколько держателей со стороны сцены живо сейчас.
    scene_shares: Arc<AtomicUsize>,
}

impl SharedGyroSource {
    pub fn new(inner: Arc<dyn MotionSource>) -> Self {
        Self {
            inner,
            live: Mutex::new(Weak::new()),
            scene_shares: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn open_new(
        &self,
        request: GyroRequest,
        live: &mut Weak<SharedGyroLease>,
    ) -> Result<Arc<SharedGyroLease>, SensorSourceError> {
        let subscription = self.inner.start_gyro(request)?;
        let lease = Arc::new(SharedGyroLease {
            subscription: Mutex::new(subscription),
        });
        *live = Arc::downgrade(&lease);
        Ok(lease)
    }

    fn share_of(lease: Arc<SharedGyroLease>) -> GyroSubscription {
        let ring = lease.ring();
        GyroSubscription::new(ring, Box::new(lease))
    }
}

impl SceneGyroSource for SharedGyroSource {
    fn start_scene_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        // Замок держится на всё открытие: два потребителя одновременно не откроют две настоящие подписки.
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        let lease = match live.upgrade() {
            Some(lease) => lease,
            None => self.open_new(request, &mut live)?,
        };
        self.scene_shares.fetch_add(1, Ordering::SeqCst);
        let share = SceneShare {
            _lease: Arc::clone(&lease),
            scene_shares: Arc::clone(&self.scene_shares),
        };
        let ring = lease.ring();
        Ok(GyroSubscription::new(ring, Box::new(share)))
    }
}

impl MotionSource for SharedGyroSource {
    fn start_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if self.scene_shares.load(Ordering::SeqCst) > 0
            && let Some(lease) = live.upgrade()
        {
            return Ok(Self::share_of(lease));
        }
        // Как сегодня: настоящий запрос платформе (занят — `AlreadyRunning`). Открытая подписка запоминается, чтобы
        // сцена могла разделить её.
        let lease = self.open_new(request, &mut live)?;
        Ok(Self::share_of(lease))
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        self.inner.start_orientation()
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        self.inner.start_gravity()
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use shell_contract::clock::BoottimeNanos;
    use shell_contract::motion::{AngularVelocity, GyroSample, SensorRate};

    use super::*;

    /// Платформа как настоящая: гироскоп монопольный (второй запуск — `AlreadyRunning`), датчик выключается вместе с подпиской.
    #[derive(Default)]
    struct ExclusiveGyroPlatform {
        starts: AtomicUsize,
        running: Arc<AtomicUsize>,
    }

    struct StopsSensor(Arc<AtomicUsize>);

    impl Drop for StopsSensor {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl MotionSource for ExclusiveGyroPlatform {
        fn start_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.running.load(Ordering::SeqCst) > 0 {
                return Err(SensorSourceError::AlreadyRunning { sensor: "gyroscope" });
            }
            self.running.fetch_add(1, Ordering::SeqCst);
            let ring = Arc::new(MotionRing::new(request.ring_capacity()));
            Ok(GyroSubscription::new(
                ring,
                Box::new(StopsSensor(Arc::clone(&self.running))),
            ))
        }

        fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
            Err(SensorSourceError::SensorAbsent { sensor: "orientation" })
        }

        fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
            Err(SensorSourceError::SensorAbsent { sensor: "gravity" })
        }
    }

    fn request() -> GyroRequest {
        GyroRequest {
            rate: SensorRate::new(NonZeroU32::new(400).expect("400")),
            retained: Duration::from_secs(1),
        }
    }

    fn sample(time_ns: i64) -> GyroSample {
        GyroSample {
            time: BoottimeNanos::from_nanos(time_ns),
            velocity: AngularVelocity {
                x_rad_per_s: 1.0,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
        }
    }

    #[test]
    fn the_scene_shares_the_ring_the_stabilizer_already_holds_instead_of_being_refused() {
        let platform = Arc::new(ExclusiveGyroPlatform::default());
        let shared = SharedGyroSource::new(platform.clone());

        let stabilizer = shared.start_gyro(request()).expect("стабилизатор открыл гироскоп");
        let scene = shared
            .start_scene_gyro(request())
            .expect("сцена получает общий гироскоп, а не отказ");

        assert!(Arc::ptr_eq(stabilizer.ring(), scene.ring()), "кольцо одно");
        stabilizer.ring().push(sample(10));
        assert_eq!(
            scene.ring().latest().map(|latest| latest.time),
            Some(BoottimeNanos::from_nanos(10)),
            "показание, положенное платформой, видно обоим"
        );
        assert_eq!(platform.starts.load(Ordering::SeqCst), 1, "настоящая подписка одна");
    }

    #[test]
    fn without_a_scene_two_regular_subscribers_behave_exactly_as_today() {
        let platform = Arc::new(ExclusiveGyroPlatform::default());
        let shared = SharedGyroSource::new(platform.clone());

        let first = shared.start_gyro(request()).expect("первый");
        let second = shared.start_gyro(request());

        assert_eq!(
            second.err(),
            Some(SensorSourceError::AlreadyRunning { sensor: "gyroscope" }),
            "второй обычный потребитель получает отказ платформы, как до сцен"
        );
        drop(first);
        assert_eq!(
            platform.running.load(Ordering::SeqCst),
            0,
            "датчик выключился вместе с подпиской"
        );
        assert!(shared.start_gyro(request()).is_ok(), "и открывается заново");
    }

    #[test]
    fn while_the_scene_holds_the_gyro_a_restarting_stabilizer_shares_instead_of_being_refused() {
        let platform = Arc::new(ExclusiveGyroPlatform::default());
        let shared = SharedGyroSource::new(platform.clone());
        let stabilizer = shared.start_gyro(request()).expect("стабилизатор");
        let scene = shared.start_scene_gyro(request()).expect("сцена");

        drop(stabilizer);
        assert_eq!(
            platform.running.load(Ordering::SeqCst),
            1,
            "сцена читает: датчик включён"
        );
        let restarted = shared
            .start_gyro(request())
            .expect("перезапуск стабилизатора посреди сцены");

        assert!(Arc::ptr_eq(restarted.ring(), scene.ring()));
        assert_eq!(
            platform.starts.load(Ordering::SeqCst),
            1,
            "вторая подписка платформе не нужна"
        );
    }

    #[test]
    fn the_sensor_stays_on_until_the_last_holder_lets_go_and_then_reopens_cleanly() {
        let platform = Arc::new(ExclusiveGyroPlatform::default());
        let shared = SharedGyroSource::new(platform.clone());
        let scene = shared
            .start_scene_gyro(request())
            .expect("сцена открыла гироскоп сама (стабилизатора нет)");
        let regular = shared.start_gyro(request()).expect("обычный потребитель делит");

        drop(scene);
        assert_eq!(
            platform.running.load(Ordering::SeqCst),
            1,
            "обычный ещё читает: датчик включён"
        );
        drop(regular);
        assert_eq!(
            platform.running.load(Ordering::SeqCst),
            0,
            "последний ушёл: датчик выключен"
        );

        let again = shared
            .start_scene_gyro(request())
            .expect("после полной остановки открывается заново");
        assert_eq!(
            platform.starts.load(Ordering::SeqCst),
            2,
            "заново — новая настоящая подписка"
        );
        drop(again);
    }

    #[test]
    fn a_platform_refusal_reaches_the_scene_and_does_not_poison_later_attempts() {
        let platform = Arc::new(ExclusiveGyroPlatform::default());
        let foreign_owner = platform
            .start_gyro(request())
            .expect("кто-то занял гироскоп мимо общего источника");
        let shared = SharedGyroSource::new(platform.clone());

        assert_eq!(
            shared.start_scene_gyro(request()).err(),
            Some(SensorSourceError::AlreadyRunning { sensor: "gyroscope" })
        );
        drop(foreign_owner);
        assert!(
            shared.start_scene_gyro(request()).is_ok(),
            "после освобождения источник работает"
        );
    }

    #[test]
    fn other_sensors_pass_through_untouched() {
        let platform = Arc::new(ExclusiveGyroPlatform::default());
        let shared = SharedGyroSource::new(platform.clone());
        assert_eq!(
            shared.start_gravity().err(),
            Some(SensorSourceError::SensorAbsent { sensor: "gravity" })
        );
        assert_eq!(
            shared.start_orientation().err(),
            Some(SensorSourceError::SensorAbsent { sensor: "orientation" })
        );
        assert_eq!(platform.starts.load(Ordering::SeqCst), 0, "гироскоп не трогали");
    }
}
