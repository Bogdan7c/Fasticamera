//! Неоднородность шума пикселей: доля пикселей, чья временная дисперсия заметно выше, чем у остальных при
//! том же сигнале (RTS-шум, дефекты). Вход для стадии дефектных и шумных пикселей (сессия 06).
//!
//! # Ожидание
//! Для пикселя ожидаемая дисперсия — эталонная модель `σ²_мод(x)`, умноженная на ПОПРАВОЧНЫЙ множитель
//! позиции серии `r = Σ измеренной / Σ модельной` (по пригодным пикселям). Множитель снимает общий
//! промах модели (например, профиль телефона занижает шум чтения вдвое) и оставляет именно разброс
//! между пикселями.
//!
//! # Порог
//! Выборочная дисперсия по `n` кадрам имеет относительный разброс `√(2/(n − 1))` (χ²): при 128 кадрах 0,125.
//! Порог `k` (настройка) должен лежать далеко за ним; отчёт хранит `√(2/(n − 1))` и признак, что `k` не
//! ближе [`SAFETY_SPREADS`] разбросов к единице. Дисперсия целых DN при σ ≲ 0,5 DN не χ², поэтому доля на
//! малых ISO — верхняя оценка.

use noise_model::{NoiseModel, NormalizedSignal, QuadPosition};
use serde::Serialize;

use crate::levels::ChannelLevels;
use crate::settings::AnalysisSettings;
use crate::temporal::TemporalStats;

/// Сколько разбросов оценки дисперсии отделяет порог от единицы, чтобы он считался безопасным.
pub const SAFETY_SPREADS: f64 = 6.0;

/// Доля «шумных» пикселей области.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct NoisyPixelReport {
    /// Порог: дисперсия пикселя выше ожидаемой в столько раз.
    pub variance_ratio_threshold: f64,
    /// Разброс отношения «выборочная / истинная дисперсия» при `n` кадрах: `√(2/(n − 1))`.
    pub sampling_spread: f64,
    /// Порог лежит не ближе [`SAFETY_SPREADS`] разбросов от единицы: ложных срабатываний от шума выборки нет.
    pub threshold_is_statistically_safe: bool,
    /// Сколько пикселей проверено (не дефектные, не пересвеченные).
    pub pixels_checked: usize,
    /// Сколько из них шумных.
    pub noisy_pixels: usize,
    /// Доля шумных среди проверенных.
    pub share: f64,
}

/// Считает долю шумных пикселей. `None` — проверять нечем (нет модели или нет пригодных пикселей).
pub fn measure_noisy_pixels(
    stats: &TemporalStats,
    levels: &ChannelLevels,
    model: &NoiseModel,
    excluded_pixels: Option<&[bool]>,
    settings: &AnalysisSettings,
) -> Option<NoisyPixelReport> {
    let width = stats.geometry.width as usize;
    // Один проход собирает (измеренная, модельная) дисперсии пригодных пикселей по позициям.
    let mut eligible: Vec<(usize, f64, f64)> = Vec::new();
    let mut measured_sum = [0.0f64; QuadPosition::COUNT];
    let mut model_sum = [0.0f64; QuadPosition::COUNT];
    for index in 0..stats.mean.len() {
        if stats.saturated_samples[index] > 0 || excluded_pixels.is_some_and(|flags| flags[index]) {
            continue;
        }
        let position = stats
            .geometry
            .position_of((index % width) as u32, (index / width) as u32);
        let signal = levels.normalize(position, stats.mean[index]);
        if signal > settings.saturation_fraction {
            continue;
        }
        let Ok(normalized) = NormalizedSignal::new(signal) else {
            continue;
        };
        let expected = model.raw_variance(position, normalized).value();
        let measured = levels.variance_to_normalized(position, stats.variance[index]);
        if expected <= 0.0 {
            continue;
        }
        measured_sum[position.index()] += measured;
        model_sum[position.index()] += expected;
        eligible.push((position.index(), measured, expected));
    }
    if eligible.is_empty() {
        return None;
    }
    let scale = std::array::from_fn::<f64, 4, _>(|p| {
        if model_sum[p] > 0.0 {
            measured_sum[p] / model_sum[p]
        } else {
            1.0
        }
    });
    let noisy = eligible
        .iter()
        .filter(|(position, measured, expected)| {
            *measured > settings.noisy_pixel_variance_ratio * scale[*position] * expected
        })
        .count();
    let degrees = f64::from(stats.frame_count.saturating_sub(1)).max(1.0);
    let sampling_spread = (2.0 / degrees).sqrt();
    Some(NoisyPixelReport {
        variance_ratio_threshold: settings.noisy_pixel_variance_ratio,
        sampling_spread,
        threshold_is_statistically_safe: settings.noisy_pixel_variance_ratio >= 1.0 + SAFETY_SPREADS * sampling_spread,
        pixels_checked: eligible.len(),
        noisy_pixels: noisy,
        share: noisy as f64 / eligible.len() as f64,
    })
}
