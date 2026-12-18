//! Замер замка хаба: сколько потоки ждут его и сколько держат (E101).
//!
//! # Зачем
//! Очередь рекордера и ячейка видоискателя живут под одним замком хаба (`StreamHub::state`): под ним рекордер
//! только снимает кадр из очереди, а копия, контрольная сумма и запись идут вне замка. Это решение (E101)
//! держится на числах: пока замок почти всегда свободен и держится микросекунды, поток камеры работы
//! рекордера и рендера не ждёт. Здесь эти числа и собираются — без замков, атомиками.
//!
//! # Кто чей
//! [`LockRole::CameraFrames`] — `offer_frame` и `offer_capture_result`, горячий путь потока камеры: его
//! ожидание — задержка кадра, его удержание — то, что видят остальные. [`LockRole::Consumers`] — всё
//! остальное под замком: рендер (опросы видоискателя), рекордер (`wait_for`, вынимание из очереди),
//! управление потоком. По удержанию `Consumers` видно, кто держит замок, когда камера ждёт.
//!
//! # Единицы
//! Максимум и сумма — в наносекундах (ожидание свободного замка обычно доли микросекунды, в микросекундах
//! сумма обнулилась бы), гистограмма — по степеням двойки в МИКРОСЕКУНДАХ: ячейка 0 — меньше 1 мкс,
//! ячейка `i` — от `2^(i-1)` до `2^i` мкс, последняя ячейка — всё, что дольше.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;

/// Сколько ячеек в гистограмме: 0 — меньше 1 мкс, 1..=19 — степени двойки, 20 — от 2^19 мкс (≈ 0,5 с) и дольше.
pub const LOCK_HISTOGRAM_BUCKETS: usize = 21;

/// Чей это проход под замком.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockRole {
    /// Горячий путь потока камеры: приём кадра и результата.
    CameraFrames,
    /// Рендер, рекордер и управление потоком.
    Consumers,
}

/// Снимок одного замера (ожидание или удержание) одной роли.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct LockTimeCounters {
    /// Сколько проходов измерено.
    pub samples: u64,
    /// Самое долгое одно ожидание/удержание, нс.
    pub max_nanos: u64,
    /// Сумма всех ожиданий/удержаний, нс (среднее = сумма / число).
    pub total_nanos: u64,
    /// Гистограмма по степеням двойки в мкс, см. [`LOCK_HISTOGRAM_BUCKETS`].
    pub micros_log2_histogram: [u64; LOCK_HISTOGRAM_BUCKETS],
}

/// Снимок замеров замка хаба: ожидание и удержание у каждой из ролей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct HubLockCounters {
    /// Сколько поток камеры ждал замок, пока его держали другие.
    pub camera_wait: LockTimeCounters,
    /// Сколько поток камеры держал замок на приёме кадра/результата.
    pub camera_hold: LockTimeCounters,
    /// Сколько ждали замок рендер, рекордер и управление.
    pub consumers_wait: LockTimeCounters,
    /// Сколько замок держали рендер, рекордер и управление.
    pub consumers_hold: LockTimeCounters,
}

/// Живой замер одного вида (атомики).
#[derive(Debug, Default)]
struct LockTimeAccounting {
    samples: AtomicU64,
    max_nanos: AtomicU64,
    total_nanos: AtomicU64,
    buckets: [AtomicU64; LOCK_HISTOGRAM_BUCKETS],
}

/// Монотонная статистика, порядок между атомиками не важен.
const ORDER: Ordering = Ordering::Relaxed;

impl LockTimeAccounting {
    fn record(&self, duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.samples.fetch_add(1, ORDER);
        self.max_nanos.fetch_max(nanos, ORDER);
        self.total_nanos.fetch_add(nanos, ORDER);
        let micros = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        if let Some(bucket) = self.buckets.get(histogram_bucket(micros)) {
            bucket.fetch_add(1, ORDER);
        }
    }

    fn snapshot(&self) -> LockTimeCounters {
        let mut micros_log2_histogram = [0_u64; LOCK_HISTOGRAM_BUCKETS];
        for (slot, bucket) in micros_log2_histogram.iter_mut().zip(&self.buckets) {
            *slot = bucket.load(ORDER);
        }
        LockTimeCounters {
            samples: self.samples.load(ORDER),
            max_nanos: self.max_nanos.load(ORDER),
            total_nanos: self.total_nanos.load(ORDER),
            micros_log2_histogram,
        }
    }
}

/// Ячейка гистограммы для `micros` микросекунд: 0 — меньше 1 мкс, иначе номер старшего бита (1 мкс → 1,
/// 2–3 → 2, 4–7 → 3, …), но не дальше последней ячейки.
pub(crate) fn histogram_bucket(micros: u64) -> usize {
    let significant_bits = u64::BITS - micros.leading_zeros();
    usize::try_from(significant_bits)
        .unwrap_or(LOCK_HISTOGRAM_BUCKETS - 1)
        .min(LOCK_HISTOGRAM_BUCKETS - 1)
}

/// Все живые замеры замка хаба.
#[derive(Debug, Default)]
pub(crate) struct HubLockAccounting {
    camera_wait: LockTimeAccounting,
    camera_hold: LockTimeAccounting,
    consumers_wait: LockTimeAccounting,
    consumers_hold: LockTimeAccounting,
}

impl HubLockAccounting {
    /// Записывает один проход под замком: сколько ждали замок и сколько его держали.
    pub(crate) fn record(&self, role: LockRole, wait: Duration, hold: Duration) {
        let (wait_counters, hold_counters) = match role {
            LockRole::CameraFrames => (&self.camera_wait, &self.camera_hold),
            LockRole::Consumers => (&self.consumers_wait, &self.consumers_hold),
        };
        wait_counters.record(wait);
        hold_counters.record(hold);
    }

    pub(crate) fn snapshot(&self) -> HubLockCounters {
        HubLockCounters {
            camera_wait: self.camera_wait.snapshot(),
            camera_hold: self.camera_hold.snapshot(),
            consumers_wait: self.consumers_wait.snapshot(),
            consumers_hold: self.consumers_hold.snapshot(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_buckets_follow_powers_of_two_microseconds() {
        assert_eq!(histogram_bucket(0), 0, "меньше микросекунды");
        assert_eq!(histogram_bucket(1), 1);
        assert_eq!(histogram_bucket(2), 2);
        assert_eq!(histogram_bucket(3), 2);
        assert_eq!(histogram_bucket(4), 3);
        assert_eq!(histogram_bucket(1023), 10);
        assert_eq!(histogram_bucket(1024), 11);
        assert_eq!(
            histogram_bucket(u64::MAX),
            LOCK_HISTOGRAM_BUCKETS - 1,
            "хвост не выходит за массив"
        );
    }

    #[test]
    fn recording_accumulates_max_sum_count_and_histogram_per_role() {
        let accounting = HubLockAccounting::default();
        accounting.record(
            LockRole::CameraFrames,
            Duration::from_nanos(400),
            Duration::from_micros(5),
        );
        accounting.record(
            LockRole::CameraFrames,
            Duration::from_micros(3),
            Duration::from_micros(9),
        );
        accounting.record(
            LockRole::Consumers,
            Duration::from_nanos(100),
            Duration::from_micros(70),
        );

        let counters = accounting.snapshot();
        assert_eq!(counters.camera_wait.samples, 2);
        assert_eq!(counters.camera_wait.max_nanos, 3_000);
        assert_eq!(counters.camera_wait.total_nanos, 3_400);
        assert_eq!(
            counters.camera_wait.micros_log2_histogram[0], 1,
            "400 нс — меньше микросекунды"
        );
        assert_eq!(counters.camera_wait.micros_log2_histogram[2], 1, "3 мкс — ячейка 2..4");
        assert_eq!(counters.camera_hold.max_nanos, 9_000);
        assert_eq!(counters.camera_hold.micros_log2_histogram[3], 1, "5 мкс — ячейка 4..8");
        assert_eq!(counters.camera_hold.micros_log2_histogram[4], 1, "9 мкс — ячейка 8..16");
        assert_eq!(counters.consumers_hold.samples, 1);
        assert_eq!(
            counters.consumers_hold.micros_log2_histogram[7], 1,
            "70 мкс — ячейка 64..128"
        );
        assert_eq!(counters.consumers_wait.max_nanos, 100, "роли не смешиваются");
    }
}
