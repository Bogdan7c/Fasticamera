//! Датчики движения: гироскоп (задел V3 README) и акселерометр для ориентации.
//!
//! Гироскоп пишется в [`MotionRing`] — кольцо последних секунд в шкале `CLOCK_BOOTTIME`
//! (та же, что у `SENSOR_TIMESTAMP` камеры, V2). Будущая стабилизация и совмещение серии
//! кадров берут из него выборку за интервал экспозиции ([`MotionRing::samples_between`]); запись сцены
//! читает кольцо курсором «всё после» с отчётом о потере ([`crate::sensor_ring`]).
//! Ориентация приходит событиями `ShellEvent::DeviceOrientation` только при смене.
//! Гравитация (наклон для блика) — отдельная подписка, см. [`crate::gravity`].

use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::clock::BoottimeNanos;
use crate::gravity::GravitySubscription;
pub use crate::sensor_ring::RingPushOutcome;
use crate::sensor_ring::{RingSample, RingStats, SampleRing};

/// Угловая скорость в радианах в секунду по осям устройства Android
/// (x — вправо по экрану, y — вверх по экрану, z — из экрана к пользователю).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AngularVelocity {
    pub x_rad_per_s: f32,
    pub y_rad_per_s: f32,
    pub z_rad_per_s: f32,
}

/// Одно показание гироскопа.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GyroSample {
    pub time: BoottimeNanos,
    pub velocity: AngularVelocity,
}

/// Частота опроса датчика в герцах (не ноль).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SensorRate(NonZeroU32);

impl SensorRate {
    pub const fn new(hertz: NonZeroU32) -> Self {
        Self(hertz)
    }

    pub const fn hertz(self) -> u32 {
        self.0.get()
    }

    /// Период опроса (1 / частота).
    pub fn sampling_period(self) -> Duration {
        Duration::from_secs(1) / self.0.get()
    }

    /// Ёмкость кольца под `retained` секунд истории: частота × окно, с запасом 10 % на дрожание
    /// частоты датчика (BMI26x отдаёт 402 Гц при запросе 400, сессия 00) — не меньше одного отсчёта.
    pub fn ring_capacity(self, retained: Duration) -> NonZeroUsize {
        // Целочисленно: частота × окно в нс × 11/10, деление с округлением вверх. В f64 выражение
        // 400 × 1 с × 1,1 даёт 440.00000000000006 и ceil превращал бы его в 441.
        const NANOS_PER_SECOND: u128 = 1_000_000_000;
        const MARGIN_NUMERATOR: u128 = 11;
        const MARGIN_DENOMINATOR: u128 = 10;
        let scaled = u128::from(self.hertz()) * retained.as_nanos() * MARGIN_NUMERATOR;
        let capacity = scaled.div_ceil(NANOS_PER_SECOND * MARGIN_DENOMINATOR);
        let capacity = usize::try_from(capacity).unwrap_or(usize::MAX);
        NonZeroUsize::new(capacity).unwrap_or(NonZeroUsize::MIN)
    }
}

/// Что делать с кольцом гироскопа: частота и сколько секунд истории держать (V9: память —
/// параметр, а не жёсткое число).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GyroRequest {
    pub rate: SensorRate,
    pub retained: Duration,
}

impl GyroRequest {
    /// Ёмкость кольца: частота × окно истории с запасом на дрожание частоты датчика
    /// (см. [`SensorRate::ring_capacity`]) — не меньше одного показания.
    pub fn ring_capacity(self) -> NonZeroUsize {
        self.rate.ring_capacity(self.retained)
    }
}

/// Кольцо последних показаний гироскопа: один писатель (поток датчика), много читателей.
/// Читатели с курсором и отчётом о потере — [`SampleRing::reader_from_oldest`] и родственные
/// (сцена RAW забирает каждое показание ровно один раз). Показание с не-числом в кольцо не попадает.
pub type MotionRing = SampleRing<GyroSample>;

/// Счётчики кольца гироскопа с начала его жизни (включая вытеснение и отброшенные не-числа).
pub type MotionRingStats = RingStats;

impl RingSample for GyroSample {
    fn time(&self) -> BoottimeNanos {
        self.time
    }

    fn is_finite(&self) -> bool {
        self.velocity.x_rad_per_s.is_finite()
            && self.velocity.y_rad_per_s.is_finite()
            && self.velocity.z_rad_per_s.is_finite()
    }
}

/// Почему источник датчиков не запустился.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SensorSourceError {
    #[error("на телефоне нет датчика {sensor}")]
    SensorAbsent { sensor: &'static str },
    #[error("датчик {sensor} уже запущен этим источником")]
    AlreadyRunning { sensor: &'static str },
    #[error("сбой платформы при запуске датчика {sensor}: {reason}")]
    PlatformFailure { sensor: &'static str, reason: String },
}

/// Работающая подписка на гироскоп. Датчик выключается, когда подписка уничтожена.
pub struct GyroSubscription {
    ring: Arc<MotionRing>,
    _stop_on_drop: Box<dyn Send>,
}

impl GyroSubscription {
    /// `stop_on_drop` — объект источника, чей `Drop` останавливает датчик.
    pub fn new(ring: Arc<MotionRing>, stop_on_drop: Box<dyn Send>) -> Self {
        Self {
            ring,
            _stop_on_drop: stop_on_drop,
        }
    }

    pub fn ring(&self) -> &Arc<MotionRing> {
        &self.ring
    }
}

/// Работающая подписка на ориентацию. События идут в очередь оболочки; здесь — счётчик
/// принятых показаний акселерометра (доказательство, что датчик жив).
pub struct OrientationSubscription {
    accelerometer_samples: Arc<AtomicU64>,
    _stop_on_drop: Box<dyn Send>,
}

impl OrientationSubscription {
    pub fn new(accelerometer_samples: Arc<AtomicU64>, stop_on_drop: Box<dyn Send>) -> Self {
        Self {
            accelerometer_samples,
            _stop_on_drop: stop_on_drop,
        }
    }

    pub fn accelerometer_samples(&self) -> u64 {
        self.accelerometer_samples.load(Ordering::Relaxed)
    }
}

/// Источник датчиков движения. Датчики работают только пока жива подписка —
/// включаются по намерению, а не всегда (батарея).
pub trait MotionSource: Send + Sync {
    fn start_gyro(&self, request: GyroRequest) -> Result<GyroSubscription, SensorSourceError>;

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError>;

    /// Подписка на вектор гравитации (наклон телефона) для блика стекла. Показания идут в
    /// [`crate::gravity::GravitySlot`] подписки; датчик выключается вместе с ней.
    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(time_ns: i64) -> GyroSample {
        GyroSample {
            time: BoottimeNanos::from_nanos(time_ns),
            velocity: AngularVelocity {
                x_rad_per_s: 0.0,
                y_rad_per_s: 0.0,
                z_rad_per_s: time_ns as f32,
            },
        }
    }

    fn ring_of(capacity: usize) -> MotionRing {
        MotionRing::new(NonZeroUsize::new(capacity).expect("ёмкость"))
    }

    /// Синтетический поток 400 Гц: 2500 мкс между показаниями.
    const PERIOD_NS: i64 = 2_500_000;

    #[test]
    fn interval_query_returns_exactly_samples_inside_bounds() {
        let ring = ring_of(1000);
        for index in 0..400 {
            ring.push(sample(index * PERIOD_NS));
        }
        // Интервал «экспозиции» 10..20 мс: показания 4..=8 (10, 12.5, 15, 17.5, 20 мс).
        let window = ring.samples_between(
            BoottimeNanos::from_nanos(10_000_000),
            BoottimeNanos::from_nanos(20_000_000),
        );
        let times: Vec<i64> = window.iter().map(|sample| sample.time.as_nanos()).collect();
        assert_eq!(times, vec![10_000_000, 12_500_000, 15_000_000, 17_500_000, 20_000_000]);
    }

    #[test]
    fn interval_outside_history_is_empty() {
        let ring = ring_of(10);
        ring.push(sample(1_000));
        assert!(
            ring.samples_between(BoottimeNanos::from_nanos(5_000), BoottimeNanos::from_nanos(9_000))
                .is_empty()
        );
        assert!(
            ring.samples_between(BoottimeNanos::from_nanos(9_000), BoottimeNanos::from_nanos(5_000))
                .is_empty()
        );
    }

    #[test]
    fn full_ring_evicts_oldest_and_counts() {
        let ring = ring_of(3);
        for index in 1..=5 {
            ring.push(sample(index));
        }
        assert_eq!(ring.len(), 3);
        let all = ring.samples_between(BoottimeNanos::from_nanos(0), BoottimeNanos::from_nanos(10));
        assert_eq!(
            all.iter().map(|sample| sample.time.as_nanos()).collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        assert_eq!(
            ring.stats(),
            MotionRingStats {
                stored: 5,
                evicted: 2,
                rejected_out_of_order: 0,
                rejected_non_finite: 0
            }
        );
        assert_eq!(ring.push(sample(6)), RingPushOutcome::StoredEvictingOldest);
    }

    #[test]
    fn out_of_order_sample_is_rejected_and_ring_stays_sorted() {
        let ring = ring_of(10);
        assert_eq!(ring.push(sample(100)), RingPushOutcome::Stored);
        assert_eq!(ring.push(sample(100)), RingPushOutcome::RejectedOutOfOrder);
        assert_eq!(ring.push(sample(50)), RingPushOutcome::RejectedOutOfOrder);
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.stats().rejected_out_of_order, 2);
        assert_eq!(ring.latest().map(|sample| sample.time.as_nanos()), Some(100));
    }

    #[test]
    fn capacity_covers_retained_window_with_jitter_margin() {
        let request = GyroRequest {
            rate: SensorRate::new(NonZeroU32::new(400).expect("частота")),
            retained: Duration::from_secs(5),
        };
        // 400 Гц × 5 с = 2000, +10 % на 402 Гц датчика.
        assert_eq!(request.ring_capacity().get(), 2200);
        let zero_window = GyroRequest {
            retained: Duration::ZERO,
            ..request
        };
        assert_eq!(zero_window.ring_capacity().get(), 1);
        let one_second = GyroRequest {
            retained: Duration::from_secs(1),
            ..request
        };
        // Регрессия: в f64 получалось 441 (ошибка округления 400 × 1,1).
        assert_eq!(one_second.ring_capacity().get(), 440);
    }

    #[test]
    fn sampling_period_matches_rate() {
        let rate = SensorRate::new(NonZeroU32::new(400).expect("частота"));
        assert_eq!(rate.sampling_period(), Duration::from_micros(2_500));
    }

    #[test]
    fn gyro_sample_roundtrips_through_json_bit_for_bit() {
        let original = GyroSample {
            time: BoottimeNanos::from_nanos(123_456_789_012),
            velocity: AngularVelocity {
                x_rad_per_s: 0.1,
                y_rad_per_s: -3.0e-5,
                z_rad_per_s: 7.123_456_7,
            },
        };
        let line = serde_json::to_string(&original).expect("запись");
        let restored: GyroSample = serde_json::from_str(&line).expect("чтение");
        assert_eq!(restored, original);
    }

    #[test]
    fn gyro_sample_with_non_finite_axis_is_dropped_and_counted_not_stored() {
        let ring = ring_of(10);
        let broken = GyroSample {
            time: BoottimeNanos::from_nanos(5),
            velocity: AngularVelocity {
                x_rad_per_s: 0.0,
                y_rad_per_s: f32::NAN,
                z_rad_per_s: 0.0,
            },
        };
        assert_eq!(ring.push(broken), RingPushOutcome::RejectedNonFinite);
        let infinite = GyroSample {
            time: BoottimeNanos::from_nanos(6),
            velocity: AngularVelocity {
                x_rad_per_s: f32::NEG_INFINITY,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
        };
        assert_eq!(ring.push(infinite), RingPushOutcome::RejectedNonFinite);
        assert!(ring.is_empty());
        assert_eq!(ring.stats().rejected_non_finite, 2);
        // Исправный отсчёт после сбоя проходит: сбой не «портит» кольцо.
        assert_eq!(ring.push(sample(7)), RingPushOutcome::Stored);
    }

    #[test]
    fn gyro_reader_gets_each_sample_once_and_loss_names_the_eviction_gap() {
        let ring = Arc::new(ring_of(3));
        let mut reader = ring.reader_from_oldest();
        for time in 1..=3 {
            ring.push(sample(time));
        }
        let first = reader.read_available();
        assert_eq!(
            first
                .samples
                .iter()
                .map(|sample| sample.time.as_nanos())
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        // Читатель замешкался: пришло ещё четыре, кольцо держит три последних → пропал отсчёт 4.
        for time in 4..=7 {
            ring.push(sample(time));
        }
        let second = reader.read_available();
        let loss = second.loss.expect("кольцо обогнало читателя");
        assert_eq!(loss.lost_samples, 1);
        assert_eq!(loss.after, Some(BoottimeNanos::from_nanos(3)));
        assert_eq!(loss.before, BoottimeNanos::from_nanos(5));
        assert_eq!(
            second
                .samples
                .iter()
                .map(|sample| sample.time.as_nanos())
                .collect::<Vec<_>>(),
            vec![5, 6, 7]
        );
        // Старые читатели кольца (выборка по интервалу) работают как раньше и ничего не сдвигают.
        let window = ring.samples_between(BoottimeNanos::from_nanos(0), BoottimeNanos::from_nanos(10));
        assert_eq!(window.len(), 3);
    }

    #[test]
    fn ring_capacity_from_rate_matches_the_gyro_request_formula() {
        let rate = SensorRate::new(NonZeroU32::new(50).expect("частота"));
        // 50 Гц × 10 с = 500, +10 % = 550.
        assert_eq!(rate.ring_capacity(Duration::from_secs(10)).get(), 550);
        assert_eq!(rate.ring_capacity(Duration::ZERO).get(), 1);
    }
}
