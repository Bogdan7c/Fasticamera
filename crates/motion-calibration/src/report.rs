//! Отчёт замера: по серии и сводка. Единственный обмен между расчётом, JSON и Markdown.
//! Числа, которых нет, — `None` (в JSON `null`, в Markdown «—»); нечисла в отчёт не попадают.

use serde::Serialize;

use crate::axes_fit::{AxesFit, AxesNotFitted};
use crate::clock_scan::ClockScanResult;
use crate::gyro_track::GyroMotionFacts;
use crate::pair_record::PairRecord;
use crate::series_source::AnalysedArea;
use crate::stats::Quantiles;
use crate::tile_rings::RingRatio;

/// Класс движения серии по гироскопу.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionClass {
    /// Штатив: гироскоп видит только шум датчика.
    Still,
    /// Дрожь рук (стоя, лёгкие движения).
    HandShake,
    /// Шаг, медленная панорама.
    SlowMotion,
    /// Быстрая панорама, бег.
    FastMotion,
    /// Гироскопа в серии недостаточно для класса.
    Unknown,
}

/// Пара через пропуск записи: названа, в итог не идёт.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SkippedPair {
    pub reference_frame: u64,
    pub target_frame: u64,
    pub missing_frames: u64,
}

/// Сколько пар и что с ними.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PairCounts {
    /// Соседние пары в итоге (после ограничителя `--max-pairs`).
    pub adjacent: usize,
    /// Пары, где есть и правда (картинка «с нуля»), и гироскоп (годные для остатков).
    pub usable: usize,
    /// Пары без правды: совмещение «с нуля» не сошлось. В заголовочные числа не идут; совмещение от
    /// подсказки гироскопа их правдой не заменяет.
    pub no_truth: usize,
    /// Пары, где гироскоп не отвечает (или не сверяется: вырезка).
    pub gyro_unavailable: usize,
    /// Пары через пропуск записи.
    pub across_recording_gap: Vec<SkippedPair>,
    /// Пары, не взятые из-за `--max-pairs`.
    pub left_out_by_limit: usize,
}

/// Остатки гироскоп → картинка.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResidualStats {
    /// Центр кадра (модуль разности сдвигов гироскопа и правды — картинки «с нуля»).
    pub center: Quantiles,
    /// Края: наибольший остаток среди четырёх углов, по парам (против правды).
    pub edges: Quantiles,
    /// То же против пути продукта — совмещения от подсказки гироскопа (для сравнения, не вывод).
    pub center_vs_product_path: Quantiles,
    pub edges_vs_product_path: Quantiles,
}

/// Разброс плиток вокруг общего переноса против размера движения (признак параллакса).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ScatterVsMotion {
    /// Медиана разброса, px, в трети пар с наименьшим сдвигом по гироскопу.
    pub low_motion_p50: Option<f64>,
    /// То же в трети пар с наибольшим сдвигом.
    pub high_motion_p50: Option<f64>,
    /// Наклон «разброс / сдвиг гироскопа» по МНК с свободным членом (px разброса на px сдвига).
    pub slope: Option<f64>,
}

/// Усиления по осям буфера: `image/gyro` отдельно по x и по y (через ноль), по картинке «с нуля».
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AxisGains {
    pub x: Option<f64>,
    pub y: Option<f64>,
}

/// Перекос затвора (картинка — правда «с нуля»).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShutterStats {
    /// По картинке: |сдвиг верхней трети − сдвиг нижней|.
    pub image_top_minus_bottom: Quantiles,
    /// По гироскопу с полосами: то же.
    pub gyro_banded_top_minus_bottom: Quantiles,
    /// Остаток (верх и низ) гироскоп→картинка с одной полосой (среднеквадратичный по двум точкам).
    pub residual_one_band: Quantiles,
    /// То же с полосами.
    pub residual_banded: Quantiles,
    /// Насколько полосы уменьшили медианный остаток верха/низа: `1 − p50(полосы)/p50(одна)`.
    pub banded_improvement: Option<f64>,
}

/// Мерцание.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FlickerStats {
    /// Размах отношения строк (доля), по парам.
    pub swing: Quantiles,
    /// Медиана выше порога настроек: полосы света могут сдвигать оценку по y.
    pub flagged: bool,
}

/// Путь продукта.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProductStats {
    pub gyro_refined_by_image: usize,
    pub gyro_only: usize,
    pub image_only: usize,
    pub unavailable: usize,
    /// |центр продукта − совмещение от подсказки|, px (должно быть ≈ 0: то же совмещение от той же подсказки).
    pub center_difference_to_hinted_image: Quantiles,
    /// |центр продукта − картинка «с нуля»|, px: насколько подсказка гироскопа меняет итог.
    pub center_difference_to_free_image: Quantiles,
}

/// Доля, которую погасила стабилизация.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum StabilizationAbsorbed {
    /// `1 − k`, где `k` — наклон «сдвиг по картинке против сдвига по гироскопу» по МНК через ноль.
    Measured {
        fraction: f64,
        pairs_used: usize,
    },
    NotMeasured {
        reason: String,
    },
}

/// Сдвиг часов серии.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClockEstimate {
    pub scan: ClockScanResult,
    /// Стабилизация объектива сбивает сравнение: оценка ориентировочная.
    pub stabilization_interferes: bool,
}

/// Ось и фокус серии.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum AxesResult {
    Fitted(AxesFit),
    NotFitted(AxesNotFitted),
}

/// Отчёт по серии.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeriesReport {
    pub series_id: String,
    pub scene: String,
    pub camera: String,
    /// `back` или `front` по профилю.
    pub facing: String,
    /// `absent` или `active_unreported` по профилю.
    pub stabilization: String,
    pub iso: Option<u32>,
    pub area: AnalysedArea,
    pub motion_class: MotionClass,
    pub gyro_motion: GyroMotionFacts,
    pub pairs: PairCounts,
    /// |сдвиг центра| по правде (картинка «с нуля»).
    pub image_shift: Quantiles,
    /// |сдвиг центра| по гироскопу.
    pub gyro_shift: Quantiles,
    pub residual: ResidualStats,
    pub shutter: ShutterStats,
    /// Доля, погашенная стабилизацией, по правде (картинка «с нуля»).
    pub stabilization_absorbed: StabilizationAbsorbed,
    /// То же по пути продукта (совмещение от подсказки гироскопа) — для сравнения.
    pub stabilization_absorbed_product_path: StabilizationAbsorbed,
    /// Отношение «картинка/гироскоп» по осям буфера (картинка «с нуля»).
    pub axis_gains: AxisGains,
    /// Отношение «картинка/гироскоп» по кольцам радиуса (картинка «с нуля»).
    pub rings: Vec<RingRatio>,
    /// Разброс плиток против движения.
    pub scatter: ScatterVsMotion,
    pub clock: ClockEstimate,
    pub axes: AxesResult,
    /// Доля плиток-выбросов среди плиток с фактурой, по всем парам.
    pub outlier_tile_share: Option<f64>,
    /// Доля блоков 8×8 с остатком выше порога, по парам.
    pub moving_block_share: Quantiles,
    pub flicker: FlickerStats,
    pub product: ProductStats,
    /// Сколько показаний или кадров ридер отбросил при чтении.
    pub reader_warnings: usize,
    /// Пары целиком (только с `--pairs-detail`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair_details: Option<Vec<PairRecord>>,
}

/// Сводка по камере: что можно сказать про камеру в целом.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CameraSummary {
    pub camera: String,
    pub series: usize,
    /// Серии, где оценка часов состоялась, минимум не на краю перебора и стабилизация не мешает.
    pub clock_estimates_ms: Vec<f64>,
    pub clock_median_ms: Option<f64>,
    /// Разброс оценки между сериями (наибольшая − наименьшая), мс: постоянен ли сдвиг.
    pub clock_spread_ms: Option<f64>,
    /// Медиана доли, погашенной стабилизацией, по сериям.
    pub stabilization_absorbed_median: Option<f64>,
    /// Медиана отношения эффективного фокуса к фокусу профиля по сериям с подгонкой, где оси совпали
    /// (при «оси не совпадают» масштаб неверной матрицы смысла не имеет).
    pub focal_ratio_median: Option<f64>,
    /// Серии с выводом «оси не совпадают».
    pub axes_mismatch_series: Vec<String>,
}

/// Дно оценки: серия на штативе и сдвиг по картинке (должен быть ≈ 0).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FloorRow {
    pub camera: String,
    pub iso: Option<u32>,
    pub series_id: String,
    pub image_shift_p50_px: Option<f64>,
    pub image_shift_p90_px: Option<f64>,
}

/// Сводка замера.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    pub cameras: Vec<CameraSummary>,
    /// Дно оценки по ISO (серии класса «покой»).
    pub floor_by_iso: Vec<FloorRow>,
    pub series_total: usize,
    pub adjacent_pairs_total: usize,
}

/// Серия, которую не посчитали: названа с причиной, в сводку не входит.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailedSeries {
    pub series_id: String,
    pub scene: String,
    pub camera: String,
    /// Причина словами (битый кадр, непригодная область и т. п.).
    pub reason: String,
}

/// Весь отчёт.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MotionReport {
    pub series: Vec<SeriesReport>,
    /// Серии, которые не посчитаны (каждая с причиной); остальные серии от них не пострадали.
    pub failed_series: Vec<FailedSeries>,
    pub summary: Summary,
    /// Сколько секунд заняло выполнение (заполняет оболочка запуска).
    pub elapsed_seconds: Option<f64>,
}
