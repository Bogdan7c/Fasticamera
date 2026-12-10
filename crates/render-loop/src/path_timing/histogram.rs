//! Гистограмма длительностей для постоянного измерителя видеопути: запись за O(1), без выделений памяти
//! и без блокировок, сводка `samples / mean / p50 / p95 / p99 / max` за «окно замера».
//!
//! # Почему корзины, а не скользящее окно выборок
//! Окно в 60 с × 60 к/с — это 3600+ выборок на каждую стадию, а стадий десятки. Хранить и сортировать выборки на
//! каждом кадре дорого, поэтому запись — это один инкремент корзины. Перцентили — «по корзинам» (точность шага
//! корзины), а сумма и максимум ведутся точно.
//!
//! # Шаг и диапазон корзин (две зоны)
//! * Мелкая зона 0–100 мс: [`BUCKET_COUNT`] = 1000 корзин по [`BUCKET_WIDTH`] = 0,1 мс. Кадр 4K60 — 16,7 мс,
//!   провал, который ищем, — единицы–десятки мс; ошибка перцентиля не больше 0,1 мс.
//! * Крупная зона 100–1000 мс: [`COARSE_BUCKET_COUNT`] = 900 корзин по [`COARSE_BUCKET_WIDTH`] = 1 мс. Нужна для
//!   задержек «кадр пришёл → показан кодеру» со стабилизацией (look-ahead даёт сотни мс по замыслу); ошибка
//!   перцентиля не больше 1 мс.
//! * Выше [`RANGE_END`] = 1000 мс — корзина переполнения: такие выборки считаются отдельно
//!   ([`DurationStats::overflow_samples`]). Перцентиль, ранг которого попал в переполнение, возвращается как НИЖНЯЯ
//!   граница переполнения ровно `RANGE_END` (а не как максимум): значение «1000 мс при `overflow_samples > 0`»
//!   читается как «не меньше 1000 мс», точный максимум всегда в `max`. Новых полей в `DurationStats` нет — на нём
//!   держатся чужие литералы.
//!
//! # Потоки
//! Пишет ровно один поток (поток рендера): запись — `Relaxed`-атомики (на aarch64 это обычные неделимые
//! инкременты, без барьеров). Атомики нужны лишь затем, чтобы гистограмму можно было делить через `Arc` между
//! владельцами состояния на потоке рендера (бэкенд, сессия камеры, кодер), не прибегая к `RefCell`/замкам:
//! бэкенд обязан быть `Send`. `clear` и `summary` зовёт тот же поток.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

/// Шаг корзины: 0,1 мс.
pub const BUCKET_WIDTH: Duration = Duration::from_micros(100);
/// Сколько корзин: 1000 × 0,1 мс = 0–100 мс. Дальше — корзина переполнения.
pub const BUCKET_COUNT: usize = 1000;

/// Шаг корзины крупной зоны (100–1000 мс): 1 мс.
pub const COARSE_BUCKET_WIDTH: Duration = Duration::from_millis(1);
/// Сколько корзин в крупной зоне: 900 × 1 мс = 100–1000 мс.
pub const COARSE_BUCKET_COUNT: usize = 900;
/// Конец диапазона гистограммы (1000 мс): всё, что не короче, — переполнение.
pub const RANGE_END: Duration = Duration::from_secs(1);

/// Ширина мелкой корзины в наносекундах (для целочисленной арифметики на горячем пути).
const BUCKET_WIDTH_NANOS: u64 = 100_000;
/// Ширина крупной корзины в наносекундах.
const COARSE_WIDTH_NANOS: u64 = 1_000_000;
/// Конец мелкой зоны (= начало крупной): 100 мс.
const FINE_END_NANOS: u64 = BUCKET_WIDTH_NANOS * BUCKET_COUNT as u64;
/// Конец диапазона в наносекундах: 1000 мс.
const RANGE_END_NANOS: u64 = FINE_END_NANOS + COARSE_WIDTH_NANOS * COARSE_BUCKET_COUNT as u64;

/// Сводка гистограммы за окно замера. Пустая гистограмма даёт [`DurationStats::default`] (нули).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DurationStats {
    /// Сколько выборок записано в окне.
    pub samples: u64,
    /// Среднее по точной сумме.
    pub mean: Duration,
    /// Медиана (по корзинам: верхняя граница корзины, не выше `max`).
    pub p50: Duration,
    /// 95-й перцентиль (по корзинам).
    pub p95: Duration,
    /// 99-й перцентиль (по корзинам).
    pub p99: Duration,
    /// Точный максимум.
    pub max: Duration,
    /// Сколько выборок оказалось не короче диапазона корзин (1000 мс). Если перцентиль равен 1000 мс при
    /// `overflow_samples > 0`, это нижняя граница («не меньше 1000 мс»), а не измеренное значение.
    pub overflow_samples: u64,
}

/// Гистограмма длительностей (см. описание модуля). Запись и сводка берут `&self`.
#[derive(Debug)]
pub struct DurationHistogram {
    /// Мелкие корзины `[i * 0,1 мс, (i + 1) * 0,1 мс)`, затем крупные `[100 мс + j * 1 мс, 100 мс + (j + 1) * 1 мс)`:
    /// один массив из `BUCKET_COUNT + COARSE_BUCKET_COUNT` корзин, индекс считается за O(1).
    buckets: Box<[AtomicU32]>,
    /// Выборки не короче `RANGE_END`.
    overflow: AtomicU64,
    samples: AtomicU64,
    /// Точная сумма, наносекунды (насыщается: переполнение u64 — 584 года).
    sum_nanos: AtomicU64,
    max_nanos: AtomicU64,
}

impl Default for DurationHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl DurationHistogram {
    /// Пустая гистограмма (одно выделение памяти на все корзины).
    pub fn new() -> Self {
        Self {
            buckets: (0..BUCKET_COUNT + COARSE_BUCKET_COUNT)
                .map(|_| AtomicU32::new(0))
                .collect(),
            overflow: AtomicU64::new(0),
            samples: AtomicU64::new(0),
            sum_nanos: AtomicU64::new(0),
            max_nanos: AtomicU64::new(0),
        }
    }

    /// Записывает одну длительность: O(1), без выделений.
    pub fn record(&self, duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        match usize::try_from(Self::bucket_index(nanos))
            .ok()
            .and_then(|index| self.buckets.get(index))
        {
            Some(bucket) => {
                bucket.fetch_add(1, Ordering::Relaxed);
            }
            None => {
                self.overflow.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.samples.fetch_add(1, Ordering::Relaxed);
        self.sum_nanos.fetch_add(nanos, Ordering::Relaxed);
        self.max_nanos.fetch_max(nanos, Ordering::Relaxed);
    }

    /// Индекс корзины для длительности: мелкая зона, затем крупная; для переполнения — индекс за концом массива.
    fn bucket_index(nanos: u64) -> u64 {
        if nanos < FINE_END_NANOS {
            nanos / BUCKET_WIDTH_NANOS
        } else if nanos < RANGE_END_NANOS {
            BUCKET_COUNT as u64 + (nanos - FINE_END_NANOS) / COARSE_WIDTH_NANOS
        } else {
            u64::MAX
        }
    }

    /// Верхняя граница корзины с индексом `index`, наносекунды.
    fn bucket_upper_edge_nanos(index: usize) -> u64 {
        if index < BUCKET_COUNT {
            (index as u64 + 1) * BUCKET_WIDTH_NANOS
        } else {
            FINE_END_NANOS + (index - BUCKET_COUNT + 1) as u64 * COARSE_WIDTH_NANOS
        }
    }

    /// Сколько выборок записано с последнего `clear`.
    pub fn samples(&self) -> u64 {
        self.samples.load(Ordering::Relaxed)
    }

    /// Начало нового окна: все выборки забыты.
    pub fn clear(&self) {
        for bucket in &*self.buckets {
            bucket.store(0, Ordering::Relaxed);
        }
        self.overflow.store(0, Ordering::Relaxed);
        self.samples.store(0, Ordering::Relaxed);
        self.sum_nanos.store(0, Ordering::Relaxed);
        self.max_nanos.store(0, Ordering::Relaxed);
    }

    /// Сводка окна. Сканирует корзины (1900 чтений): звать на опросе диагностики, а не на каждом кадре.
    pub fn summary(&self) -> DurationStats {
        let samples = self.samples.load(Ordering::Relaxed);
        if samples == 0 {
            return DurationStats::default();
        }
        let max_nanos = self.max_nanos.load(Ordering::Relaxed);
        let sum_nanos = self.sum_nanos.load(Ordering::Relaxed);
        let percentile = |quantile: f64| Duration::from_nanos(self.percentile_nanos(quantile, samples, max_nanos));
        DurationStats {
            samples,
            mean: Duration::from_nanos(sum_nanos / samples),
            p50: percentile(0.50),
            p95: percentile(0.95),
            p99: percentile(0.99),
            max: Duration::from_nanos(max_nanos),
            overflow_samples: self.overflow.load(Ordering::Relaxed),
        }
    }

    /// Перцентиль «ближайшего ранга» по корзинам: верхняя граница корзины, в которой накоплен нужный ранг,
    /// но не выше точного максимума; ранг, ушедший в переполнение, — нижняя граница переполнения `RANGE_END`
    /// (точный максимум — в `DurationStats::max`).
    fn percentile_nanos(&self, quantile: f64, samples: u64, max_nanos: u64) -> u64 {
        let rank = ((quantile * samples as f64).ceil() as u64).clamp(1, samples);
        let mut accumulated = 0_u64;
        for (index, bucket) in self.buckets.iter().enumerate() {
            accumulated += u64::from(bucket.load(Ordering::Relaxed));
            if accumulated >= rank {
                return Self::bucket_upper_edge_nanos(index).min(max_nanos);
            }
        }
        RANGE_END_NANOS
    }
}

/// Распределение небольшого целого (шагов за пробуждение, кадров в очереди): корзина на значение, последняя
/// корзина `N - 1` означает «`N - 1` и больше».
#[derive(Debug)]
pub struct CountDistribution<const N: usize> {
    bins: [AtomicU64; N],
}

impl<const N: usize> Default for CountDistribution<N> {
    fn default() -> Self {
        Self {
            bins: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

impl<const N: usize> CountDistribution<N> {
    /// Записывает значение; всё, что не меньше `N - 1`, считается в последнюю корзину.
    pub fn record(&self, value: usize) {
        if let Some(bin) = self.bins.get(value.min(N.saturating_sub(1))) {
            bin.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Начало нового окна.
    pub fn clear(&self) {
        for bin in &self.bins {
            bin.store(0, Ordering::Relaxed);
        }
    }

    /// Текущие счётчики по корзинам.
    pub fn snapshot(&self) -> [u64; N] {
        std::array::from_fn(|index| self.bins[index].load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis_f(value: f64) -> Duration {
        Duration::from_secs_f64(value / 1_000.0)
    }

    #[test]
    fn empty_histogram_gives_a_zero_summary() {
        let histogram = DurationHistogram::new();
        assert_eq!(histogram.summary(), DurationStats::default());
        assert_eq!(histogram.samples(), 0);
    }

    #[test]
    fn percentiles_of_one_to_hundred_ms_are_found_within_one_bucket() {
        let histogram = DurationHistogram::new();
        // 1,0 … 99,9 мс шагом 0,1 (999 выборок) в обратном порядке: порядок поступления не важен.
        for tenth in (10..1000u32).rev() {
            histogram.record(millis_f(f64::from(tenth) / 10.0));
        }
        let stats = histogram.summary();
        assert_eq!(stats.samples, 990);
        let close = |actual: Duration, expected_ms: f64| {
            let difference = (actual.as_secs_f64() * 1_000.0 - expected_ms).abs();
            assert!(difference <= 0.11, "ожидали ~{expected_ms} мс, получили {actual:?}");
        };
        close(stats.p50, 50.45);
        close(stats.p95, 95.0);
        close(stats.p99, 99.0);
        assert_eq!(stats.max, millis_f(99.9), "максимум точный, не по корзинам");
        assert_eq!(stats.overflow_samples, 0);
    }

    #[test]
    fn mean_and_max_are_exact_not_bucketed() {
        let histogram = DurationHistogram::new();
        histogram.record(Duration::from_nanos(1_234_567));
        histogram.record(Duration::from_nanos(3_000_001));
        let stats = histogram.summary();
        assert_eq!(stats.mean, Duration::from_nanos((1_234_567 + 3_000_001) / 2));
        assert_eq!(stats.max, Duration::from_nanos(3_000_001));
        assert!(stats.p99 <= stats.max, "перцентиль не бывает выше точного максимума");
    }

    #[test]
    fn samples_between_100_and_1000_ms_keep_their_own_percentiles_and_are_not_overflow() {
        let histogram = DurationHistogram::new();
        for _ in 0..98 {
            histogram.record(Duration::from_millis(2));
        }
        histogram.record(Duration::from_millis(250));
        histogram.record(Duration::from_millis(400));
        let stats = histogram.summary();
        assert_eq!(stats.samples, 100);
        assert_eq!(stats.overflow_samples, 0, "250 и 400 мс — внутри диапазона 1000 мс");
        assert!(
            stats.p95 <= Duration::from_millis(3),
            "95 % выборок — по 2 мс: {:?}",
            stats.p95
        );
        assert!(
            stats.p99 >= Duration::from_millis(250) && stats.p99 <= Duration::from_millis(251),
            "ранг 99 — крупная корзина 250 мс, а не максимум 400: {:?}",
            stats.p99
        );
        assert_eq!(stats.max, Duration::from_millis(400));
    }

    #[test]
    fn a_duration_of_exactly_the_range_end_is_overflow_and_one_nanosecond_less_is_not() {
        let histogram = DurationHistogram::new();
        histogram.record(RANGE_END - Duration::from_nanos(1));
        assert_eq!(histogram.summary().overflow_samples, 0);
        histogram.record(RANGE_END);
        assert_eq!(histogram.summary().overflow_samples, 1);
    }

    #[test]
    fn percentiles_in_the_100_to_1000_ms_zone_are_found_within_one_millisecond() {
        let histogram = DurationHistogram::new();
        // 100…999 мс шагом 1 мс (900 выборок): p50 ≈ 550, p95 ≈ 955, p99 ≈ 991.
        for millis in (100..1000u64).rev() {
            histogram.record(Duration::from_millis(millis));
        }
        let stats = histogram.summary();
        assert_eq!(stats.samples, 900);
        assert_eq!(stats.overflow_samples, 0);
        let close = |actual: Duration, expected_ms: f64| {
            let difference = (actual.as_secs_f64() * 1_000.0 - expected_ms).abs();
            assert!(difference <= 1.01, "ожидали ~{expected_ms} мс, получили {actual:?}");
        };
        close(stats.p50, 550.0);
        close(stats.p95, 955.0);
        close(stats.p99, 991.0);
        assert_eq!(stats.max, Duration::from_millis(999));
        // Телефонный случай: «все выборки около 217,82 мс» больше не вырождается в максимум другого значения.
        let phone = DurationHistogram::new();
        for micros in [217_820u64, 218_100, 230_000, 240_500, 217_900] {
            phone.record(Duration::from_micros(micros));
        }
        let phone_stats = phone.summary();
        assert!(phone_stats.p50 >= Duration::from_micros(218_100) && phone_stats.p50 <= Duration::from_micros(219_100));
        assert!(
            phone_stats.p50 < phone_stats.p95,
            "p50 {:?} должен быть меньше p95 {:?}",
            phone_stats.p50,
            phone_stats.p95
        );
    }

    #[test]
    fn the_100_ms_boundary_goes_to_the_first_coarse_bucket_and_99_9_ms_stays_fine() {
        let fine = DurationHistogram::new();
        fine.record(Duration::from_micros(99_900));
        assert_eq!(
            fine.summary().p50,
            Duration::from_micros(99_900),
            "последняя мелкая корзина: граница 100 мс, но не выше max"
        );
        let coarse = DurationHistogram::new();
        coarse.record(Duration::from_millis(100));
        coarse.record(Duration::from_micros(100_900));
        let stats = coarse.summary();
        assert_eq!(stats.samples, 2);
        // Обе выборки — в первой крупной корзине [100;101): верхняя граница 101 мс, но не выше max.
        assert_eq!(stats.p99, Duration::from_micros(100_900));
        assert_eq!(stats.overflow_samples, 0);
    }

    #[test]
    fn a_rank_inside_the_overflow_reports_the_overflow_lower_bound_not_the_max() {
        let histogram = DurationHistogram::new();
        for _ in 0..90 {
            histogram.record(Duration::from_millis(5));
        }
        for millis in [1_200u64, 1_500, 2_000, 3_500, 7_000, 1_001, 1_100, 1_900, 2_500, 9_000] {
            histogram.record(Duration::from_millis(millis));
        }
        let stats = histogram.summary();
        assert_eq!(stats.overflow_samples, 10);
        assert!(stats.p50 <= Duration::from_millis(6));
        assert_eq!(
            stats.p99, RANGE_END,
            "ранг в переполнении — нижняя граница «не меньше 1000 мс»"
        );
        assert_eq!(
            stats.max,
            Duration::from_millis(9_000),
            "точный максимум остаётся в max"
        );
    }

    #[test]
    fn clear_forgets_every_old_sample() {
        let histogram = DurationHistogram::new();
        for _ in 0..10 {
            histogram.record(Duration::from_millis(90));
        }
        histogram.record(Duration::from_millis(500));
        histogram.clear();
        assert_eq!(histogram.summary(), DurationStats::default());
        histogram.record(Duration::from_millis(1));
        let stats = histogram.summary();
        assert_eq!(stats.samples, 1);
        assert_eq!(
            stats.max,
            Duration::from_millis(1),
            "старые 500 мс в новое окно не попали"
        );
        assert_eq!(stats.overflow_samples, 0);
    }

    #[test]
    fn a_whole_minute_of_sixty_hertz_fits_into_one_window() {
        let histogram = DurationHistogram::new();
        for _ in 0..3_700 {
            histogram.record(Duration::from_micros(16_700));
        }
        assert_eq!(histogram.summary().samples, 3_700);
    }

    #[test]
    fn count_distribution_clamps_the_tail_and_clears() {
        let distribution = CountDistribution::<4>::default();
        for value in [0, 1, 1, 3, 4, 9] {
            distribution.record(value);
        }
        assert_eq!(
            distribution.snapshot(),
            [1, 2, 0, 3],
            "4 и 9 попали в последнюю корзину «3 и больше»"
        );
        distribution.clear();
        assert_eq!(distribution.snapshot(), [0; 4]);
    }
}
