//! Гироскоп и гравитация из сцены за контрактом [`MotionSource`].
//!
//! Оси и единицы — те же, что записал телефон (`SensorEvent` Android); метка — `leg.to_pc` записанной. Гравитация,
//! как на телефоне, общая: все подписки смотрят в один ящик, и поздняя видит его историю. Гироскоп у каждой подписки
//! свой (телефон вторую подписку отвергает; здесь она разрешена и получает отсчёты с места подключения).
//!
//! На стоп-кадре отсчёты продолжают идти в записанном темпе от «телефона на штативе»: гироскоп — нули, гравитация —
//! значение в момент стоящего кадра.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use camera_source::NoticeKind;
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravitySlot, GravitySource, GravitySubscription};
use shell_contract::motion::{
    AngularVelocity, GyroRequest, GyroSample, GyroSubscription, MotionRing, MotionSource, OrientationSubscription,
    SensorSourceError,
};

use super::cursor::{Stamped, TrackCursor, typical_period_ns, value_at};
use super::library::SceneTracks;
use super::worker::{SensorPump, Worker};
use super::{Context, orientation};
use crate::timeline::LegKind;

const GYRO_SENSOR: &str = "gyroscope";
const GRAVITY_SENSOR: &str = "gravity";

/// Общий ящик гравитации и его поток.
struct SharedGravity {
    slot: Arc<GravitySlot>,
    _worker: Worker,
}

pub(super) struct SceneMotion {
    context: Arc<Context>,
    gravity: Mutex<Weak<SharedGravity>>,
}

impl SceneMotion {
    pub(super) fn new(context: Arc<Context>) -> Self {
        Self {
            context,
            gravity: Mutex::new(Weak::new()),
        }
    }

    /// Есть ли датчик хоть в одной сцене.
    fn require(&self, sensor: &'static str, present: impl Fn(&SceneTracks) -> bool) -> Result<(), SensorSourceError> {
        if self.context.scenes.iter().any(present) {
            Ok(())
        } else {
            Err(SensorSourceError::SensorAbsent { sensor })
        }
    }
}

/// Запускает поток, который по мере наступления меток отдаёт отсчёты дорожки `track` в `publish`.
///
/// `at_rest` — что показывает этот датчик у неподвижного телефона, если в стоящий момент сцены он показывал аргумент.
fn spawn_feeder<Value: Copy + 'static>(
    context: Arc<Context>,
    sensor: &'static str,
    track: fn(&SceneTracks) -> &[Stamped<Value>],
    at_rest: fn(Value) -> Value,
    mut publish: impl FnMut(BoottimeNanos, Value) + Send + 'static,
) -> Result<Worker, SensorSourceError> {
    let prehistory_ns = i64::try_from(context.config.prehistory.as_nanos()).unwrap_or(i64::MAX);
    let mut cursor = TrackCursor::new(context.time.boottime_ns(), prehistory_ns);
    let tick = context.config.sensor_tick;
    let timeline = context.timeline.clone();
    let worker_context = Arc::clone(&context);
    let pump = SensorPump::new(move || {
        let Some((leg, scene)) = context.current() else { return };
        let samples = track(scene);
        if samples.is_empty() {
            context.raise(
                &format!("motion.{sensor}"),
                NoticeKind::Unavailable,
                format!("в сцене нет датчика {sensor}"),
            );
        }
        let now = context.sensor_now();
        if matches!(leg.kind, LegKind::Still { .. }) {
            let Some(held) = value_at(samples, leg.scene_start_ns) else {
                return;
            };
            let period_ns = typical_period_ns(samples).unwrap_or_else(|| nanos_of(context.config.sensor_tick));
            for stamp_ns in cursor.take_still(&leg, period_ns, now) {
                publish(BoottimeNanos::from_nanos(stamp_ns), at_rest(held));
            }
            return;
        }
        for index in cursor.take_due(&leg, samples, now) {
            let sample = samples[index];
            publish(BoottimeNanos::from_nanos(leg.to_pc(sample.scene_ns)), sample.value);
        }
    });
    timeline.attach_pump(&pump);
    let tick_pump = move || {
        // Под водителем отсчёты уходят только по его заказу.
        if !worker_context.is_driven() {
            pump.run();
        }
    };
    Worker::spawn(&format!("sim-{sensor}"), tick, tick_pump).map_err(|error| SensorSourceError::PlatformFailure {
        sensor,
        reason: error.to_string(),
    })
}

fn nanos_of(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
}

impl MotionSource for SceneMotion {
    fn start_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        self.require(GYRO_SENSOR, |scene| !scene.gyro.is_empty())?;
        let ring = Arc::new(MotionRing::new(request.ring_capacity()));
        let writer = Arc::clone(&ring);
        let worker = spawn_feeder(
            Arc::clone(&self.context),
            GYRO_SENSOR,
            |scene| &scene.gyro,
            // Неподвижный телефон не вращается.
            |_| AngularVelocity {
                x_rad_per_s: 0.0,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
            move |time, velocity| {
                // Отказы кольца (не-число) считает оно само; порядок меток обеспечил курсор.
                let _ = writer.push(GyroSample { time, velocity });
            },
        )?;
        Ok(GyroSubscription::new(ring, Box::new(worker)))
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        self.require(orientation::ACCELEROMETER_SENSOR, |scene| {
            !scene.accelerometer.is_empty()
        })?;
        orientation::subscribe(Arc::clone(&self.context))
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        self.require(GRAVITY_SENSOR, |scene| !scene.gravity.is_empty())?;
        let mut current = self.gravity.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = match current.upgrade() {
            Some(shared) => shared,
            None => {
                let slot = Arc::new(GravitySlot::with_history_capacity(
                    self.context.shell.gravity.history_capacity,
                ));
                let writer = Arc::clone(&slot);
                let worker = spawn_feeder(
                    Arc::clone(&self.context),
                    GRAVITY_SENSOR,
                    |scene| &scene.gravity,
                    |held| held,
                    move |time, vector| writer.publish(GravitySample { time, vector }),
                )?;
                let shared = Arc::new(SharedGravity { slot, _worker: worker });
                *current = Arc::downgrade(&shared);
                shared
            }
        };
        let slot = Arc::clone(&shared.slot);
        Ok(GravitySubscription::new(slot, Box::new(shared)).with_source(GravitySource::Injected))
    }
}
