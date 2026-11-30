//! Закрытый объектив: уровень чёрного, горячие и «застрявшие» пиксели.
//!
//! # Чёрный
//! Для каждой позиции квадрата — медиана и среднее временных средних пикселей. Они сравниваются с чёрным
//! паспорта: статическим (характеристики камеры) и динамическим (покадровым, если HAL его сообщает), в DN и в
//! нормированных единицах (`/ (белый − чёрный)`).
//!
//! # Горячие пиксели
//! Пиксель горячий, если его временное среднее выше медианы позиции на `max(k·σ_темн, минимум в DN)`, где
//! `σ_темн` — корень медианной дисперсии позиции (типичный временной шум тёмного пикселя). Медиана, а не
//! паспортный чёрный: она сама несёт сдвиг чёрного и не зависит от того, как HAL его округлил. Отдельная
//! сводка по абсолютным уровням (5 и 20 DN по умолчанию) нужна для сверки с чужими оценками.
//!
//! «Застрявший» — пиксель, чья дисперсия меньше доли `stuck_variance_fraction` от медианной дисперсии
//! позиции: он не шумит, как все остальные (замёрзшее значение).

use noise_model::QuadPosition;
use serde::Serialize;

use crate::levels::ChannelLevels;
use crate::robust::median;
use crate::settings::AnalysisSettings;
use crate::temporal::TemporalStats;

/// Чёрный одной позиции квадрата.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct BlackChannel {
    /// Медиана временных средних, DN.
    pub median_dn: f64,
    /// Среднее временных средних, DN.
    pub mean_dn: f64,
    /// Медиана минус статический чёрный паспорта, DN.
    pub median_minus_static_dn: f64,
    /// То же в нормированных единицах.
    pub median_minus_static_normalized: f64,
    /// Среднее минус статический чёрный, DN.
    pub mean_minus_static_dn: f64,
    /// Медиана минус динамический чёрный, DN (если он есть).
    pub median_minus_dynamic_dn: Option<f64>,
    /// То же в нормированных единицах.
    pub median_minus_dynamic_normalized: Option<f64>,
    /// Типичный временной шум тёмного пикселя (корень медианной дисперсии), DN.
    pub dark_sigma_dn: f64,
}

/// Сколько пикселей выше медианы позиции хотя бы на `level_dn`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ExcessCount {
    /// Уровень, DN.
    pub level_dn: f64,
    /// Пикселей во всей области (по всем позициям).
    pub pixels: usize,
}

/// Горячие и застрявшие пиксели области.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DefectsReport {
    /// Порог горячего пикселя по позициям, DN над медианой.
    pub hot_threshold_dn: [f64; QuadPosition::COUNT],
    /// Горячих пикселей по порогу позиции.
    pub hot_pixels: usize,
    /// Горячих на мегапиксель области.
    pub hot_per_megapixel: f64,
    /// Застрявших пикселей.
    pub stuck_pixels: usize,
    /// Застрявших на мегапиксель области.
    pub stuck_per_megapixel: f64,
    /// Сводка по абсолютным уровням превышения над медианой.
    pub excess_counts: Vec<ExcessCount>,
    /// Наибольшее превышение над медианой позиции, DN.
    pub strongest_excess_dn: f64,
}

/// «Тёмный хвост»: пиксели закрытого объектива, подогретые выше чёрного на `k·σ_темн`. В модель шума не идёт.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DarkTailReport {
    /// Множитель σ_темн, по которому выбран хвост (из настроек).
    pub sigma_multiplier: f64,
    /// Пикселей области.
    pub pixels: usize,
    /// Пикселей в хвосте.
    pub tail_pixels: usize,
    /// Доля хвоста.
    pub tail_fraction: f64,
    /// Средняя временная дисперсия пикселей хвоста, DN² (`None` — хвоста нет).
    pub tail_mean_variance_dn2: Option<f64>,
    /// Средняя временная дисперсия остальных пикселей, DN².
    pub bulk_mean_variance_dn2: f64,
    /// Во сколько раз дисперсия хвоста выше остальных (`None` — хвоста нет или остальные без шума).
    pub tail_to_bulk_variance: Option<f64>,
}

/// Описывает тёмный хвост области (по всем позициям квадрата вместе, относительно медианы своей позиции).
pub fn measure_dark_tail(stats: &TemporalStats, settings: &AnalysisSettings) -> DarkTailReport {
    let references = position_references(stats, settings);
    let width = stats.geometry.width as usize;
    let (mut tail_sum, mut tail_count, mut bulk_sum, mut bulk_count) = (0.0, 0usize, 0.0, 0usize);
    for index in 0..stats.mean.len() {
        let position = stats
            .geometry
            .position_of((index % width) as u32, (index / width) as u32);
        let reference = references[position.index()];
        let limit = settings.dark_tail_sigma_multiplier * reference.median_variance.sqrt();
        if stats.mean[index] - reference.median_mean >= limit {
            tail_sum += stats.variance[index];
            tail_count += 1;
        } else {
            bulk_sum += stats.variance[index];
            bulk_count += 1;
        }
    }
    let tail_mean = (tail_count > 0).then(|| tail_sum / tail_count as f64);
    let bulk_mean = if bulk_count > 0 {
        bulk_sum / bulk_count as f64
    } else {
        0.0
    };
    DarkTailReport {
        sigma_multiplier: settings.dark_tail_sigma_multiplier,
        pixels: stats.mean.len(),
        tail_pixels: tail_count,
        tail_fraction: tail_count as f64 / stats.mean.len().max(1) as f64,
        tail_mean_variance_dn2: tail_mean,
        bulk_mean_variance_dn2: bulk_mean,
        tail_to_bulk_variance: tail_mean.filter(|_| bulk_mean > 0.0).map(|tail| tail / bulk_mean),
    }
}

/// Чёрный и дефекты области закрытого объектива.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DarkReport {
    /// Чёрный по позициям квадрата.
    pub black: [BlackChannel; QuadPosition::COUNT],
    /// Дефекты пикселей.
    pub defects: DefectsReport,
    /// Тёмный хвост (в модель шума не входит).
    pub tail: DarkTailReport,
}

/// Позиции пикселей и значения по позициям: одна проходка по области.
fn values_by_position(stats: &TemporalStats) -> [Vec<usize>; QuadPosition::COUNT] {
    let width = stats.geometry.width as usize;
    let mut groups: [Vec<usize>; QuadPosition::COUNT] = Default::default();
    for index in 0..stats.mean.len() {
        let position = stats
            .geometry
            .position_of((index % width) as u32, (index / width) as u32);
        groups[position.index()].push(index);
    }
    groups
}

/// Опорные величины позиции квадрата для поиска дефектов: медианы и порог горячего пикселя.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionReference {
    /// Медиана временных средних позиции, DN.
    pub median_mean: f64,
    /// Медиана временных дисперсий позиции, DN².
    pub median_variance: f64,
    /// Порог горячего пикселя: превышение над медианой, DN.
    pub hot_threshold_dn: f64,
}

/// Опорные величины по четырём позициям (единственное место, где считается порог дефекта).
pub fn position_references(
    stats: &TemporalStats,
    settings: &AnalysisSettings,
) -> [PositionReference; QuadPosition::COUNT] {
    let groups = values_by_position(stats);
    QuadPosition::all().map(|position| {
        let indices = &groups[position.index()];
        let means: Vec<f64> = indices.iter().map(|i| stats.mean[*i]).collect();
        let variances: Vec<f64> = indices.iter().map(|i| stats.variance[*i]).collect();
        let median_variance = median(&variances).unwrap_or(0.0);
        PositionReference {
            median_mean: median(&means).unwrap_or(0.0),
            median_variance,
            hot_threshold_dn: (settings.hot_sigma_multiplier * median_variance.sqrt()).max(settings.hot_min_excess_dn),
        }
    })
}

/// Карта дефектных пикселей области: `true` — горячий или «застрявший» (те же критерии, что в [`measure_dark`]).
pub fn defect_flags(stats: &TemporalStats, settings: &AnalysisSettings) -> Vec<bool> {
    let references = position_references(stats, settings);
    let width = stats.geometry.width as usize;
    (0..stats.mean.len())
        .map(|index| {
            let position = stats
                .geometry
                .position_of((index % width) as u32, (index / width) as u32);
            let reference = references[position.index()];
            let hot = stats.mean[index] - reference.median_mean >= reference.hot_threshold_dn;
            let stuck = reference.median_variance > 0.0
                && stats.variance[index] < settings.stuck_variance_fraction * reference.median_variance;
            hot || stuck
        })
        .collect()
}

/// Анализ чёрного и дефектов. `static_black` и `dynamic_black` — уровни паспорта по позициям.
pub fn measure_dark(
    stats: &TemporalStats,
    levels: &ChannelLevels,
    static_black: [f64; QuadPosition::COUNT],
    dynamic_black: Option<[f64; QuadPosition::COUNT]>,
    settings: &AnalysisSettings,
) -> DarkReport {
    let groups = values_by_position(stats);
    let references = position_references(stats, settings);
    let mut hot_threshold_dn = [0.0; QuadPosition::COUNT];
    let mut excess_counts: Vec<ExcessCount> = settings
        .hot_reference_levels_dn
        .iter()
        .map(|level| ExcessCount {
            level_dn: *level,
            pixels: 0,
        })
        .collect();
    let (mut hot, mut stuck, mut strongest) = (0usize, 0usize, f64::MIN);
    let black = QuadPosition::all().map(|position| {
        let indices = &groups[position.index()];
        let means: Vec<f64> = indices.iter().map(|i| stats.mean[*i]).collect();
        let variances: Vec<f64> = indices.iter().map(|i| stats.variance[*i]).collect();
        let PositionReference {
            median_mean,
            median_variance,
            hot_threshold_dn: threshold,
        } = references[position.index()];
        let dark_sigma_dn = median_variance.sqrt();
        hot_threshold_dn[position.index()] = threshold;
        for (&mean, &variance) in means.iter().zip(&variances) {
            let excess = mean - median_mean;
            strongest = strongest.max(excess);
            if excess >= threshold {
                hot += 1;
            }
            if median_variance > 0.0 && variance < settings.stuck_variance_fraction * median_variance {
                stuck += 1;
            }
            for count in &mut excess_counts {
                if excess >= count.level_dn {
                    count.pixels += 1;
                }
            }
        }
        let mean_of_means = means.iter().sum::<f64>() / means.len().max(1) as f64;
        let static_level = static_black[position.index()];
        let range = levels.range_of(position);
        BlackChannel {
            median_dn: median_mean,
            mean_dn: mean_of_means,
            median_minus_static_dn: median_mean - static_level,
            median_minus_static_normalized: (median_mean - static_level) / range,
            mean_minus_static_dn: mean_of_means - static_level,
            median_minus_dynamic_dn: dynamic_black.map(|dynamic| median_mean - dynamic[position.index()]),
            median_minus_dynamic_normalized: dynamic_black
                .map(|dynamic| (median_mean - dynamic[position.index()]) / range),
            dark_sigma_dn,
        }
    });
    let megapixels = stats.geometry.sample_count() as f64 / 1e6;
    DarkReport {
        tail: measure_dark_tail(stats, settings),
        black,
        defects: DefectsReport {
            hot_threshold_dn,
            hot_pixels: hot,
            hot_per_megapixel: hot as f64 / megapixels,
            stuck_pixels: stuck,
            stuck_per_megapixel: stuck as f64 / megapixels,
            excess_counts,
            strongest_excess_dn: if strongest == f64::MIN { 0.0 } else { strongest },
        },
    }
}
