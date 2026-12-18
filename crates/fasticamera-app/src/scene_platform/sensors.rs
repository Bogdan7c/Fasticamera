//! Датчики сцены: гироскоп, гравитация, акселерометр, необработанные гироскоп и акселерометр, датчики света у задней
//! камеры. Открываются на СТАРТЕ сцены и выключаются в её конце — вне сцены ни одного лишнего датчика (E63).
//!
//! # Кто что держит
//! * Гироскоп — общая подписка ([`SharedGyroSource`](super::SharedGyroSource)): в режиме ВИДЕО то же кольцо читает
//!   стабилизатор, и сцена пишет ровно те показания, по которым считается картинка.
//! * Гравитация — общий ящик оболочки (там своё разделение между подписчиками).
//! * Остальное — собственные подписки оболочки ([`shell_contract::raw_sensor::SceneSensorSource`]).
//!
//! Подписки гироскопа и гравитации прикреплены к источнику ([`SensorFeed::kept_alive_by`]): датчик живёт, пока сцена
//! его читает, и выключается вместе с закрытием сцены.
//!
//! # Что обязательно
//! Гироскоп, гравитация и акселерометр: без них физику сцены не воспроизвести (FR76) — отказ любого не даёт сцене
//! начаться. Необработанные гироскоп и акселерометр и датчики производителя (у других телефонов их нет): отсутствие
//! или сбой — запись в лог и сцена без них; формат записывает только то, что открылось.

use std::sync::Arc;

use raw_series::scene::{SensorDescriptor, SensorKind, SensorReporting};
use raw_series_recorder::{SensorFeed, SensorFeedError};
use shell_contract::gravity::GravitySource;
use shell_contract::motion::{GyroRequest, MotionSource};
use shell_contract::raw_sensor::{RawSensorKind, RawSensorStartError, SceneSensorSource as PlatformSceneSensors};

use super::SceneGyroSource;
use crate::scene_recording::{SceneSensorSource, SensorsRefusal};

const LOG_TARGET: &str = "fasticamera::scene_platform";

/// Числовой тип платформы датчика гироскопа (`Sensor.TYPE_GYROSCOPE`, `ASENSOR_TYPE_GYROSCOPE`).
const PLATFORM_TYPE_GYROSCOPE: i32 = 4;
/// Числовой тип платформы датчика гравитации (`Sensor.TYPE_GRAVITY`, `ASENSOR_TYPE_GRAVITY`).
const PLATFORM_TYPE_GRAVITY: i32 = 9;
/// Числовой тип платформы акселерометра (`Sensor.TYPE_ACCELEROMETER`): на нём считается запасная гравитация.
const PLATFORM_TYPE_ACCELEROMETER: i32 = 1;

/// Датчики сцены на платформе.
pub struct SceneSensors {
    /// Гироскоп сцены: подписка, общая с рендером.
    gyro: Arc<dyn SceneGyroSource>,
    /// Гравитация (общий ящик оболочки).
    motion: Arc<dyn MotionSource>,
    gyro_request: GyroRequest,
    /// Датчики сцены оболочки: акселерометр, необработанные, датчики производителя.
    platform: Arc<dyn PlatformSceneSensors>,
}

impl SceneSensors {
    pub fn new(
        gyro: Arc<dyn SceneGyroSource>,
        motion: Arc<dyn MotionSource>,
        gyro_request: GyroRequest,
        platform: Arc<dyn PlatformSceneSensors>,
    ) -> Self {
        Self {
            gyro,
            motion,
            gyro_request,
            platform,
        }
    }

    fn open_gyroscope(&self) -> Result<SensorFeed, SensorsRefusal> {
        let subscription = self
            .gyro
            .start_scene_gyro(self.gyro_request)
            .map_err(|error| refusal("гироскоп", &error))?;
        let descriptor = gyroscope_descriptor(self.gyro_request);
        let feed = SensorFeed::gyroscope(Arc::clone(subscription.ring()), descriptor).map_err(feed_refusal)?;
        Ok(feed.kept_alive_by(Box::new(subscription)))
    }

    fn open_gravity(&self) -> Result<SensorFeed, SensorsRefusal> {
        let subscription = self
            .motion
            .start_gravity()
            .map_err(|error| refusal("гравитация", &error))?;
        let descriptor = gravity_descriptor(subscription.source());
        let feed = SensorFeed::gravity(Arc::clone(subscription.slot()), descriptor).map_err(feed_refusal)?;
        Ok(feed.kept_alive_by(Box::new(subscription)))
    }

    /// Датчики оболочки по её списку запросов (порядок списка стабилен: от него порядок записей сцены).
    fn open_platform_sensors(&self, feeds: &mut Vec<SensorFeed>) -> Result<(), SensorsRefusal> {
        for request in self.platform.scene_sensor_requests() {
            let kind = request.kind.clone();
            match self.platform.start_raw_sensor(request) {
                Ok(subscription) => feeds.push(SensorFeed::raw(subscription)),
                // Порядок вызовов нарушен: датчик уже занят кем-то ещё. Это ошибка приложения, а не «нет железа».
                Err(error @ RawSensorStartError::AlreadyRunning { .. }) => {
                    return Err(SensorsRefusal {
                        message: error.to_string(),
                    });
                }
                Err(error) if is_required(&kind) => {
                    return Err(SensorsRefusal {
                        message: error.to_string(),
                    });
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, sensor = %kind.label(), %error, "датчик сцены не открылся: сцена без него");
                }
            }
        }
        Ok(())
    }
}

/// Без этого датчика сцена не начинается.
fn is_required(kind: &RawSensorKind) -> bool {
    matches!(kind, RawSensorKind::Accelerometer)
}

fn refusal(sensor: &str, error: &dyn std::fmt::Display) -> SensorsRefusal {
    SensorsRefusal {
        message: format!("{sensor}: {error}"),
    }
}

fn feed_refusal(error: SensorFeedError) -> SensorsRefusal {
    SensorsRefusal {
        message: error.to_string(),
    }
}

impl SceneSensorSource for SceneSensors {
    fn open_feeds(&self) -> Result<Vec<SensorFeed>, SensorsRefusal> {
        // Порядок: гироскоп, гравитация, затем датчики оболочки. Любой отказ роняет уже открытые подписки (Drop) —
        // датчики выключаются, ничего не остаётся включённым.
        let mut feeds = vec![self.open_gyroscope()?, self.open_gravity()?];
        self.open_platform_sensors(&mut feeds)?;
        Ok(feeds)
    }
}

/// Описание гироскопа: что известно приложению. Путь подписки (`MotionSource`) платформенных паспортных данных не
/// отдаёт, поэтому имя, производитель, шаг значений и режим отчёта не сообщены: поля `Option` пусты, а строки и шаг
/// помечены как «не сообщено» (E103: без выдуманных значений).
fn gyroscope_descriptor(request: GyroRequest) -> SensorDescriptor {
    SensorDescriptor {
        kind: SensorKind::Gyroscope,
        name: "gyroscope (default, calibrated)".to_owned(),
        vendor: String::new(),
        platform_type: PLATFORM_TYPE_GYROSCOPE,
        platform_string_type: "android.sensor.gyroscope".to_owned(),
        version: None,
        // Шаг значений у вычисленного/подменяемого вектора неизвестен: честное «не сообщено», а не заглушка.
        resolution: None,
        max_range: None,
        min_delay_us: None,
        requested_rate_hz: Some(request.rate.hertz() as f32),
        value_count: 3,
        reporting_mode: Some(SensorReporting::Continuous),
        is_wake_up: None,
        fifo_max_events: None,
        fifo_reserved_events: None,
    }
}

/// Описание гравитации: вектор даёт либо готовый датчик платформы, либо акселерометр с нашим фильтром — это
/// важно знать читателю сцены, поэтому путь назван в имени, а тип платформы соответствует тому, что реально читали.
fn gravity_descriptor(source: GravitySource) -> SensorDescriptor {
    let (name, platform_type, string_type) = match source {
        GravitySource::DedicatedSensor => (
            "gravity (platform sensor)",
            PLATFORM_TYPE_GRAVITY,
            "android.sensor.gravity",
        ),
        GravitySource::FilteredAccelerometer => (
            "gravity (accelerometer, low-pass filtered by the app)",
            PLATFORM_TYPE_ACCELEROMETER,
            "android.sensor.accelerometer",
        ),
        GravitySource::Unspecified | GravitySource::Injected => (
            "gravity (source not reported)",
            PLATFORM_TYPE_GRAVITY,
            "android.sensor.gravity",
        ),
    };
    SensorDescriptor {
        kind: SensorKind::Gravity,
        name: name.to_owned(),
        vendor: String::new(),
        platform_type,
        platform_string_type: string_type.to_owned(),
        version: None,
        // Шаг значений у вычисленного/подменяемого вектора неизвестен: честное «не сообщено», а не заглушка.
        resolution: None,
        max_range: None,
        min_delay_us: None,
        requested_rate_hz: None,
        value_count: 3,
        reporting_mode: Some(SensorReporting::Continuous),
        is_wake_up: None,
        fifo_max_events: None,
        fifo_reserved_events: None,
    }
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU32, NonZeroUsize};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use shell_contract::gravity::{GravitySlot, GravitySubscription};
    use shell_contract::motion::{
        GyroSubscription, MotionRing, OrientationSubscription, SensorRate, SensorSourceError,
    };
    use shell_contract::raw_sensor::fake::FakeSceneSensorSource;
    use shell_contract::raw_sensor::{PlatformValue, RawSensorRequest, SensorPlatformInfo, SensorReportingMode};

    use super::*;

    /// Источник движения: гироскоп и гравитация включены, пока жива их подписка (счётчик `running`).
    struct FakeMotion {
        running: Arc<AtomicUsize>,
        gyro_error: Option<SensorSourceError>,
        gravity_source: GravitySource,
    }

    struct Running(Arc<AtomicUsize>);

    impl Running {
        fn start(counter: &Arc<AtomicUsize>) -> Self {
            counter.fetch_add(1, Ordering::SeqCst);
            Self(Arc::clone(counter))
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl SceneGyroSource for FakeMotion {
        fn start_scene_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
            if let Some(error) = &self.gyro_error {
                return Err(error.clone());
            }
            let ring = Arc::new(MotionRing::new(request.ring_capacity()));
            Ok(GyroSubscription::new(ring, Box::new(Running::start(&self.running))))
        }
    }

    impl MotionSource for FakeMotion {
        fn start_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
            if let Some(error) = &self.gyro_error {
                return Err(error.clone());
            }
            let ring = Arc::new(MotionRing::new(request.ring_capacity()));
            Ok(GyroSubscription::new(ring, Box::new(Running::start(&self.running))))
        }

        fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
            Err(SensorSourceError::SensorAbsent { sensor: "orientation" })
        }

        fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
            Ok(
                GravitySubscription::new(Arc::new(GravitySlot::new()), Box::new(Running::start(&self.running)))
                    .with_source(self.gravity_source),
            )
        }
    }

    fn gyro_request() -> GyroRequest {
        GyroRequest {
            rate: SensorRate::new(NonZeroU32::new(400).expect("400")),
            retained: Duration::from_secs(1),
        }
    }

    fn platform_info(string_type: &str) -> SensorPlatformInfo {
        SensorPlatformInfo {
            name: string_type.to_owned(),
            vendor: "test".to_owned(),
            type_code: 1,
            string_type: string_type.to_owned(),
            handle: Some(1),
            is_wake_up: false,
            version: PlatformValue::NotExposedByNdk,
            resolution: 0.1,
            max_range: PlatformValue::NotExposedByNdk,
            min_delay_us: 0,
            max_delay_us: PlatformValue::NotExposedByNdk,
            reporting_mode: SensorReportingMode::Continuous,
            fifo_max_events: 0,
            fifo_reserved_events: 0,
        }
    }

    fn rate() -> SensorRate {
        SensorRate::new(NonZeroU32::new(400).expect("400"))
    }

    fn light_kind() -> RawSensorKind {
        RawSensorKind::Vendor {
            string_type: "qti.sensor.light_rear".to_owned(),
        }
    }

    fn requests() -> Vec<RawSensorRequest> {
        vec![
            RawSensorRequest::continuous(RawSensorKind::Accelerometer, rate(), Duration::from_secs(1)),
            RawSensorRequest::continuous(RawSensorKind::GyroscopeUncalibrated, rate(), Duration::from_secs(1)),
            RawSensorRequest::on_change(light_kind(), NonZeroUsize::new(64).expect("64")),
        ]
    }

    fn platform_with(sensors: &[RawSensorKind]) -> Arc<FakeSceneSensorSource> {
        let mut source = FakeSceneSensorSource::new(requests());
        for kind in sensors {
            source = source.with_sensor(kind.clone(), platform_info(&kind.label()));
        }
        Arc::new(source)
    }

    fn motion(gyro_error: Option<SensorSourceError>) -> (Arc<FakeMotion>, Arc<AtomicUsize>) {
        let running = Arc::new(AtomicUsize::new(0));
        let motion = Arc::new(FakeMotion {
            running: Arc::clone(&running),
            gyro_error,
            gravity_source: GravitySource::FilteredAccelerometer,
        });
        (motion, running)
    }

    #[test]
    fn a_scene_opens_gyro_gravity_accelerometer_and_the_present_extras_and_closing_it_switches_everything_off() {
        let (motion, running) = motion(None);
        let platform = platform_with(&[RawSensorKind::Accelerometer, RawSensorKind::GyroscopeUncalibrated]);
        let sensors = SceneSensors::new(motion.clone(), motion, gyro_request(), platform.clone());

        let feeds = sensors.open_feeds().expect("датчики открылись");

        let kinds: Vec<SensorKind> = feeds.iter().map(|feed| feed.descriptor().kind).collect();
        assert_eq!(
            kinds,
            [
                SensorKind::Gyroscope,
                SensorKind::Gravity,
                SensorKind::Accelerometer,
                SensorKind::GyroscopeUncalibrated
            ],
            "света у задней камеры на этом телефоне нет: сцена без него"
        );
        assert_eq!(running.load(Ordering::SeqCst), 2, "гироскоп и гравитация включены");
        assert_eq!(
            platform.active_sensors(),
            2,
            "акселерометр и необработанный гироскоп включены"
        );

        drop(feeds);
        assert_eq!(
            running.load(Ordering::SeqCst),
            0,
            "сцена закрыта: гироскоп и гравитация выключены"
        );
        assert_eq!(platform.active_sensors(), 0, "и датчики оболочки выключены");
    }

    #[test]
    fn the_gyroscope_descriptor_names_what_is_known_and_leaves_the_rest_empty() {
        let (motion, _running) = motion(None);
        let sensors = SceneSensors::new(
            motion.clone(),
            motion,
            gyro_request(),
            platform_with(&[RawSensorKind::Accelerometer]),
        );
        let feeds = sensors.open_feeds().expect("датчики открылись");
        let gyro = feeds[0].descriptor();
        assert_eq!(gyro.requested_rate_hz, Some(400.0));
        assert_eq!(gyro.value_count, 3);
        assert_eq!(gyro.platform_type, 4, "ASENSOR_TYPE_GYROSCOPE");
        assert_eq!(gyro.version, None, "путь подписки версии не знает: пусто, а не выдумка");
        assert_eq!(gyro.max_range, None);
        assert_eq!(
            gyro.resolution, None,
            "шаг гироскопа приложения не спрашивали: пусто, а не заглушка 0.0"
        );
        let gravity = feeds[1].descriptor();
        assert_eq!(gravity.resolution, None, "шаг гравитации тоже не известен");
        let accelerometer = feeds[2].descriptor();
        assert_eq!(
            accelerometer.resolution,
            Some(0.1),
            "акселерометр идёт из платформы: её разрешение записано числом"
        );
        assert!(
            gravity.name.contains("accelerometer"),
            "путь гравитации назван: {}",
            gravity.name
        );
        assert_eq!(gravity.platform_type, 1, "читали акселерометр");
    }

    #[test]
    fn a_missing_required_sensor_refuses_the_scene_and_leaves_nothing_switched_on() {
        let (motion, running) = motion(None);
        // Акселерометра на «телефоне» нет.
        let platform = platform_with(&[RawSensorKind::GyroscopeUncalibrated]);
        let sensors = SceneSensors::new(motion.clone(), motion, gyro_request(), platform.clone());

        let refusal = sensors
            .open_feeds()
            .err()
            .expect("без акселерометра сцена не начинается");

        assert!(refusal.message.contains("accelerometer"), "{refusal}");
        assert_eq!(
            running.load(Ordering::SeqCst),
            0,
            "гироскоп и гравитация, уже открытые, выключены"
        );
        assert_eq!(platform.active_sensors(), 0);
    }

    #[test]
    fn a_gyroscope_refusal_names_the_sensor_and_opens_nothing_else() {
        let (motion, running) = motion(Some(SensorSourceError::PlatformFailure {
            sensor: "gyroscope",
            reason: "registerListener failed".to_owned(),
        }));
        let platform = platform_with(&[RawSensorKind::Accelerometer]);
        let sensors = SceneSensors::new(motion.clone(), motion, gyro_request(), platform.clone());

        let refusal = sensors.open_feeds().err().expect("без гироскопа сцена не начинается");

        assert!(refusal.message.starts_with("гироскоп"), "{refusal}");
        assert!(refusal.message.contains("registerListener failed"), "{refusal}");
        assert_eq!(running.load(Ordering::SeqCst), 0);
        assert_eq!(platform.start_attempts(), 0, "до датчиков оболочки не дошли");
    }

    #[test]
    fn a_failing_optional_sensor_is_skipped_but_an_already_taken_one_is_a_bug_and_refuses() {
        let (motion, _running) = motion(None);
        let failing = Arc::new(
            FakeSceneSensorSource::new(requests())
                .with_sensor(RawSensorKind::Accelerometer, platform_info("accelerometer"))
                .with_failing_sensor(RawSensorKind::GyroscopeUncalibrated, "enable failed"),
        );
        let feeds = SceneSensors::new(motion.clone(), motion.clone(), gyro_request(), failing)
            .open_feeds()
            .expect("необязательный датчик не остановил сцену");
        assert_eq!(feeds.len(), 3, "гироскоп, гравитация, акселерометр");
        drop(feeds);

        // Датчик занят кем-то ещё: порядок запусков нарушен, это не «нет железа».
        let taken = platform_with(&[RawSensorKind::Accelerometer, RawSensorKind::GyroscopeUncalibrated]);
        let _holder = taken
            .start_raw_sensor(RawSensorRequest::continuous(
                RawSensorKind::GyroscopeUncalibrated,
                rate(),
                Duration::from_secs(1),
            ))
            .expect("кто-то занял датчик");
        let refusal = SceneSensors::new(motion.clone(), motion, gyro_request(), taken)
            .open_feeds()
            .err()
            .expect("занятый датчик — отказ");
        assert!(refusal.message.contains("gyroscope_uncalibrated"), "{refusal}");
    }
}
