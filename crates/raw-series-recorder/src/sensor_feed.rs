//! Источники датчиков сцены: приложение отдаёт кольца и подписки, рекордер сам читает их курсором.
//!
//! # Зачем так
//! Сцена обязана получить КАЖДОЕ показание ровно один раз и узнать о потере явно (E80, FR76). Для этого читатель
//! кольца (`RingReader`) двухфазный: сначала смотрит пачку, курсор двигается только после записи. Читатель
//! создаётся не при подготовке, а когда известна метка первого записанного кадра: данные нужны с запасом ДО
//! неё (`sensor_lead_ms`), а не с момента, когда приложение подписалось. Поэтому приложение отдаёт источник
//! (кольцо, ящик гравитации, подписку), а не готового читателя.
//!
//! Описание датчика гироскопа и гравитации даёт приложение, описание остальных — платформа
//! ([`describe_raw_sensor`]): рекордер видит оба словаря и переводит одно в другое сам.

use std::sync::Arc;

use crate::run_report::SubscriptionRejects;
use raw_series::scene::{SensorDescriptor, SensorKind, SensorReporting, SensorSample, SensorValues};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravitySlot};
use shell_contract::motion::{GyroSample, MotionRing};
use shell_contract::raw_sensor::{
    PlatformValue, RAW_SENSOR_MAX_VALUES, RawSensorDescription, RawSensorKind, RawSensorRate, RawSensorSample,
    RawSensorSubscription, SensorReportingMode,
};
use shell_contract::sensor_ring::{RingBatch, RingReader, RingSample, SampleLoss};

/// Описание датчика не годится для сцены.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SensorFeedError {
    #[error("источник датчика {expected:?} получил описание вида {got:?}")]
    WrongKind { expected: SensorKind, got: SensorKind },
}

/// Что вернул один опрос датчика: потеря перед пачкой (если кольцо обогнало читателя) и показания.
pub(crate) struct SensorPoll {
    pub(crate) loss: Option<SampleLoss>,
    pub(crate) samples: Vec<SensorSample>,
    /// Показания, которые не удалось перевести в формат сцены (число значений больше предела): не молчим о них.
    pub(crate) unconvertible: u64,
}

/// Читатель датчика без привязки к типу показаний: опрос и подтверждение (двухфазное чтение).
pub(crate) trait SensorBatchSource: Send {
    /// Смотрит, что пришло после курсора, курсор не двигает.
    fn poll(&mut self) -> SensorPoll;
    /// Принимает последнюю пачку: курсор встаёт за ней. Зовётся после записи.
    fn commit(&mut self);
    /// Что подписка источника отбросила как не-число. По умолчанию подписки нет.
    fn subscription_rejects(&self) -> SubscriptionRejects {
        SubscriptionRejects::NoSubscription
    }
}

/// Читатель кольца отсчётов одного типа с переводом в показание сцены.
struct RingSource<S: RingSample> {
    reader: RingReader<S>,
    convert: fn(&S) -> Option<SensorSample>,
    peeked: Option<RingBatch<S>>,
}

impl<S: RingSample> SensorBatchSource for RingSource<S> {
    fn poll(&mut self) -> SensorPoll {
        let batch = self.reader.peek_available();
        let mut unconvertible = 0;
        let samples = batch
            .samples
            .iter()
            .filter_map(|sample| {
                let converted = (self.convert)(sample);
                if converted.is_none() {
                    unconvertible += 1;
                }
                converted
            })
            .collect();
        let loss = batch.loss;
        self.peeked = Some(batch);
        SensorPoll {
            loss,
            samples,
            unconvertible,
        }
    }

    fn commit(&mut self) {
        if let Some(batch) = self.peeked.take() {
            self.reader.acknowledge(&batch);
        }
    }
}

/// Как открыть читателя датчика с заданной метки.
type OpenSource = Box<dyn FnOnce(BoottimeNanos) -> Box<dyn SensorBatchSource> + Send>;

/// Источник датчика сцены: описание и способ открыть читателя. Собирается конструкторами по типу источника.
pub struct SensorFeed {
    pub(crate) descriptor: SensorDescriptor,
    pub(crate) open: OpenSource,
}

/// Читатель датчика, который держит подписку живой, пока сцена читает датчик.
struct HeldSource {
    inner: Box<dyn SensorBatchSource>,
    _keepalive: Box<dyn Send>,
}

impl SensorBatchSource for HeldSource {
    fn poll(&mut self) -> SensorPoll {
        self.inner.poll()
    }

    fn commit(&mut self) {
        self.inner.commit();
    }

    fn subscription_rejects(&self) -> SubscriptionRejects {
        self.inner.subscription_rejects()
    }
}

/// Читатель кольца подписки: держит саму подписку (датчик включён, пока она жива) и отдаёт её счёт отброшенного.
struct SubscribedSource {
    reading: RingSource<RawSensorSample>,
    subscription: RawSensorSubscription,
}

impl SensorBatchSource for SubscribedSource {
    fn poll(&mut self) -> SensorPoll {
        self.reading.poll()
    }

    fn commit(&mut self) {
        self.reading.commit();
    }

    fn subscription_rejects(&self) -> SubscriptionRejects {
        SubscriptionRejects::NonFinite(self.subscription.stats().rejected_non_finite)
    }
}

impl SensorFeed {
    /// Описание датчика, как оно попадёт в сцену.
    pub fn descriptor(&self) -> &SensorDescriptor {
        &self.descriptor
    }

    /// Привязывает к источнику то, что держит датчик включённым (подписка гироскопа, гравитации): оно живёт, пока
    /// сцена читает датчик, и уничтожается вместе с читателем при закрытии сцены. Без этого датчик, который
    /// приложение открыло только ради сцены, выключился бы, как только приложение выпустило подписку из рук.
    /// У датчиков сцены ([`Self::raw`]) подписка уже внутри и этого не требуется.
    #[must_use]
    pub fn kept_alive_by(mut self, keepalive: Box<dyn Send>) -> Self {
        let open = self.open;
        self.open = Box::new(move |from| {
            Box::new(HeldSource {
                inner: open(from),
                _keepalive: keepalive,
            })
        });
        self
    }

    /// Гироскоп: кольцо датчика вращения и его описание из платформы (вид — `Gyroscope`, три значения).
    pub fn gyroscope(ring: Arc<MotionRing>, descriptor: SensorDescriptor) -> Result<Self, SensorFeedError> {
        check_kind(&descriptor, SensorKind::Gyroscope)?;
        Ok(Self {
            descriptor,
            open: Box::new(move |from| {
                Box::new(RingSource {
                    reader: ring.reader_from_time(from),
                    convert: gyro_sample,
                    peeked: None,
                })
            }),
        })
    }

    /// Гравитация: история ящика гравитации и описание из платформы (вид — `Gravity`, три значения).
    pub fn gravity(slot: Arc<GravitySlot>, descriptor: SensorDescriptor) -> Result<Self, SensorFeedError> {
        check_kind(&descriptor, SensorKind::Gravity)?;
        Ok(Self {
            descriptor,
            open: Box::new(move |from| {
                Box::new(RingSource {
                    reader: slot.history_reader_from_time(from),
                    convert: gravity_sample,
                    peeked: None,
                })
            }),
        })
    }

    /// Датчик сцены (акселерометр, необработанные, света): описание берётся из подписки.
    /// Подписка живёт, пока живёт источник, и выключает датчик, когда сцена закрыта.
    pub fn raw(subscription: RawSensorSubscription) -> Self {
        let descriptor = describe_raw_sensor(subscription.description());
        Self {
            descriptor,
            open: Box::new(move |from| {
                let reader = subscription.reader_from_time(from);
                Box::new(SubscribedSource {
                    reading: RingSource {
                        reader,
                        convert: raw_sample,
                        peeked: None,
                    },
                    subscription,
                })
            }),
        }
    }
}

fn check_kind(descriptor: &SensorDescriptor, expected: SensorKind) -> Result<(), SensorFeedError> {
    if descriptor.kind == expected {
        Ok(())
    } else {
        Err(SensorFeedError::WrongKind {
            expected,
            got: descriptor.kind,
        })
    }
}

fn gyro_sample(sample: &GyroSample) -> Option<SensorSample> {
    let velocity = sample.velocity;
    Some(SensorSample {
        time: sample.time,
        values: SensorValues::triple(velocity.x_rad_per_s, velocity.y_rad_per_s, velocity.z_rad_per_s),
    })
}

fn gravity_sample(sample: &GravitySample) -> Option<SensorSample> {
    Some(SensorSample {
        time: sample.time,
        values: SensorValues::triple(sample.vector.x, sample.vector.y, sample.vector.z),
    })
}

fn raw_sample(sample: &RawSensorSample) -> Option<SensorSample> {
    SensorSample::new(sample.time, sample.values()).ok()
}

/// Значение платформы в описание формата: «NDK не отдаёт» — `None` (в файле `null`), а не выдуманное число.
fn reported<Value>(value: PlatformValue<Value>) -> Option<Value> {
    match value {
        PlatformValue::Reported(value) => Some(value),
        PlatformValue::NotExposedByNdk => None,
    }
}

/// Режим отчёта платформы словами формата сцены.
fn reporting_of(mode: SensorReportingMode) -> SensorReporting {
    match mode {
        SensorReportingMode::Continuous => SensorReporting::Continuous,
        SensorReportingMode::OnChange => SensorReporting::OnChange,
        SensorReportingMode::OneShot => SensorReporting::OneShot,
        SensorReportingMode::SpecialTrigger => SensorReporting::SpecialTrigger,
        SensorReportingMode::Other(code) => SensorReporting::Other { code },
    }
}

/// Переводит описание датчика платформы в описание формата сцены.
///
/// Чего NDK не отдаёт (версия, предел измерения), в описании `None`, а не заглушка: ноль и `-1` — настоящие значения.
/// Размеры аппаратной очереди передаются как отдала платформа, в том числе `-1` («недопустимо»): описание не чинится.
/// Дескриптор датчика (`handle`) в сцену не идёт: он живёт только внутри процесса и на другой машине ничего не значит.
pub fn describe_raw_sensor(description: &RawSensorDescription) -> SensorDescriptor {
    let platform = &description.platform;
    let (kind, value_count) = match &description.kind {
        RawSensorKind::Accelerometer => (SensorKind::Accelerometer, 3),
        RawSensorKind::GyroscopeUncalibrated => (SensorKind::GyroscopeUncalibrated, 6),
        RawSensorKind::AccelerometerUncalibrated => (SensorKind::AccelerometerUncalibrated, 6),
        // Датчик производителя: события несут все 16 значений «как есть» (формат производителя неизвестен).
        RawSensorKind::Vendor { .. } => (SensorKind::Vendor, RAW_SENSOR_MAX_VALUES as u8),
    };
    SensorDescriptor {
        kind,
        name: platform.name.clone(),
        vendor: platform.vendor.clone(),
        platform_type: platform.type_code,
        platform_string_type: platform.string_type.clone(),
        version: reported(platform.version),
        // NDK разрешение отдаёт всегда (`ASensor_getResolution`), поэтому здесь оно сообщено.
        resolution: Some(platform.resolution),
        max_range: reported(platform.max_range),
        // NDK минимальную задержку отдаёт всегда (`ASensor_getMinDelay`), поэтому здесь она сообщена.
        min_delay_us: Some(platform.min_delay_us),
        requested_rate_hz: match description.requested_rate {
            RawSensorRate::Hertz(rate) => Some(rate.hertz() as f32),
            RawSensorRate::PlatformDefault => None,
        },
        value_count,
        reporting_mode: Some(reporting_of(platform.reporting_mode)),
        is_wake_up: Some(platform.is_wake_up),
        fifo_max_events: Some(platform.fifo_max_events),
        fifo_reserved_events: Some(platform.fifo_reserved_events),
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use shell_contract::motion::{AngularVelocity, SensorRate};
    use shell_contract::raw_sensor::{SensorPlatformInfo, SensorReportingMode};

    use super::*;

    fn platform(version: PlatformValue<i32>, max_range: PlatformValue<f32>) -> SensorPlatformInfo {
        SensorPlatformInfo {
            name: "qti light".to_owned(),
            vendor: "QTI".to_owned(),
            type_code: 33_171_031,
            string_type: "qti.sensor.light_rear".to_owned(),
            handle: Some(7),
            is_wake_up: false,
            version,
            resolution: 0.5,
            max_range,
            min_delay_us: 0,
            max_delay_us: PlatformValue::NotExposedByNdk,
            reporting_mode: SensorReportingMode::OnChange,
            fifo_max_events: 0,
            fifo_reserved_events: 0,
        }
    }

    #[test]
    fn vendor_sensor_keeps_all_sixteen_values_and_marks_what_ndk_does_not_report() {
        let description = RawSensorDescription {
            kind: RawSensorKind::Vendor {
                string_type: "qti.sensor.light_rear".to_owned(),
            },
            requested_rate: RawSensorRate::PlatformDefault,
            platform: platform(PlatformValue::NotExposedByNdk, PlatformValue::NotExposedByNdk),
        };

        let descriptor = describe_raw_sensor(&description);

        assert_eq!(descriptor.kind, SensorKind::Vendor);
        assert_eq!(descriptor.value_count, 16);
        assert_eq!(descriptor.version, None, "NDK версию не отдаёт: пусто, а не заглушка");
        assert_eq!(descriptor.max_range, None, "NDK предел не отдаёт: пусто, а не заглушка");
        assert_eq!(descriptor.requested_rate_hz, None, "частоту не просили");
        assert_eq!(descriptor.platform_string_type, "qti.sensor.light_rear");
    }

    #[test]
    fn reported_values_and_requested_rate_pass_through_and_kinds_map_to_value_counts() {
        let rate = SensorRate::new(std::num::NonZeroU32::new(400).expect("400"));
        let mut description = RawSensorDescription {
            kind: RawSensorKind::GyroscopeUncalibrated,
            requested_rate: RawSensorRate::Hertz(rate),
            platform: platform(PlatformValue::Reported(3), PlatformValue::Reported(34.9)),
        };

        let gyro = describe_raw_sensor(&description);
        assert_eq!((gyro.kind, gyro.value_count), (SensorKind::GyroscopeUncalibrated, 6));
        assert_eq!((gyro.version, gyro.max_range), (Some(3), Some(34.9)));
        assert_eq!(gyro.requested_rate_hz, Some(400.0));

        description.kind = RawSensorKind::Accelerometer;
        assert_eq!(describe_raw_sensor(&description).value_count, 3);
        description.kind = RawSensorKind::AccelerometerUncalibrated;
        assert_eq!(describe_raw_sensor(&description).value_count, 6);
    }

    #[test]
    fn source_commits_only_after_the_batch_is_accepted() {
        let ring = Arc::new(MotionRing::new(NonZeroUsize::new(8).expect("8")));
        for time in [10, 20, 30] {
            ring.push(GyroSample {
                time: BoottimeNanos::from_nanos(time),
                velocity: AngularVelocity {
                    x_rad_per_s: time as f32,
                    y_rad_per_s: 0.0,
                    z_rad_per_s: 0.0,
                },
            });
        }
        let descriptor = SensorDescriptor {
            kind: SensorKind::Gyroscope,
            name: "gyro".to_owned(),
            vendor: "x".to_owned(),
            platform_type: 4,
            platform_string_type: "android.sensor.gyroscope".to_owned(),
            version: Some(1),
            resolution: Some(0.001),
            max_range: Some(34.0),
            min_delay_us: Some(2_500),
            requested_rate_hz: Some(400.0),
            value_count: 3,
            reporting_mode: None,
            is_wake_up: None,
            fifo_max_events: None,
            fifo_reserved_events: None,
        };
        let feed = SensorFeed::gyroscope(Arc::clone(&ring), descriptor).expect("вид совпал");
        let mut source = (feed.open)(BoottimeNanos::from_nanos(20));

        let first = source.poll();
        let again_without_commit = source.poll();
        source.commit();
        let after_commit = source.poll();

        assert_eq!(first.samples.len(), 2, "с метки 20: показания 20 и 30");
        assert_eq!(first.samples[0].values.as_slice(), &[20.0, 0.0, 0.0]);
        assert_eq!(again_without_commit.samples.len(), 2, "без подтверждения пачка та же");
        assert!(
            after_commit.samples.is_empty(),
            "после подтверждения отданное не повторяется"
        );
    }

    #[test]
    fn feed_rejects_a_descriptor_of_another_kind() {
        let ring = Arc::new(MotionRing::new(NonZeroUsize::MIN));
        let descriptor = SensorDescriptor {
            kind: SensorKind::Gravity,
            name: "g".to_owned(),
            vendor: "x".to_owned(),
            platform_type: 9,
            platform_string_type: "android.sensor.gravity".to_owned(),
            version: Some(1),
            resolution: Some(0.1),
            max_range: Some(20.0),
            min_delay_us: Some(0),
            requested_rate_hz: None,
            value_count: 3,
            reporting_mode: None,
            is_wake_up: None,
            fifo_max_events: None,
            fifo_reserved_events: None,
        };
        assert!(matches!(
            SensorFeed::gyroscope(ring, descriptor),
            Err(SensorFeedError::WrongKind {
                expected: SensorKind::Gyroscope,
                got: SensorKind::Gravity
            })
        ));
    }

    /// Охранник: считает, жив ли он (его уничтожение — выключение датчика).
    struct AliveFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);

    impl Drop for AliveFlag {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn gyroscope_descriptor() -> SensorDescriptor {
        SensorDescriptor {
            kind: SensorKind::Gyroscope,
            name: "gyroscope".to_owned(),
            vendor: "test".to_owned(),
            platform_type: 4,
            platform_string_type: "android.sensor.gyroscope".to_owned(),
            version: None,
            resolution: None,
            max_range: None,
            min_delay_us: None,
            requested_rate_hz: Some(400.0),
            value_count: 3,
            reporting_mode: None,
            is_wake_up: None,
            fifo_max_events: None,
            fifo_reserved_events: None,
        }
    }

    #[test]
    fn a_gyroscope_feed_holds_its_keepalive_until_the_reader_is_dropped_and_still_reads_samples() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let ring = Arc::new(MotionRing::new(NonZeroUsize::new(8).expect("8")));
        ring.push(shell_contract::motion::GyroSample {
            time: BoottimeNanos::from_nanos(1_000),
            velocity: AngularVelocity {
                x_rad_per_s: 0.5,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
        });
        let alive = Arc::new(AtomicBool::new(true));
        let feed = SensorFeed::gyroscope(ring, gyroscope_descriptor())
            .expect("описание гироскопа")
            .kept_alive_by(Box::new(AliveFlag(Arc::clone(&alive))));
        assert!(alive.load(Ordering::SeqCst), "до открытия читателя датчик держится");

        let mut reader = (feed.open)(BoottimeNanos::from_nanos(0));
        assert!(alive.load(Ordering::SeqCst), "пока сцена читает, подписка жива");
        let poll = reader.poll();
        assert_eq!(poll.samples.len(), 1, "обёртка отдаёт показания как есть");
        reader.commit();

        drop(reader);
        assert!(
            !alive.load(Ordering::SeqCst),
            "читатель закрыт вместе со сценой — подписка отпущена и датчик выключается"
        );
    }

    #[test]
    fn a_feed_that_never_opened_its_reader_releases_the_keepalive_with_the_feed() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let ring = Arc::new(MotionRing::new(NonZeroUsize::new(8).expect("8")));
        let alive = Arc::new(AtomicBool::new(true));
        let feed = SensorFeed::gyroscope(ring, gyroscope_descriptor())
            .expect("описание гироскопа")
            .kept_alive_by(Box::new(AliveFlag(Arc::clone(&alive))));
        drop(feed);
        assert!(
            !alive.load(Ordering::SeqCst),
            "сцена не началась — датчик не остаётся включённым"
        );
    }
}
