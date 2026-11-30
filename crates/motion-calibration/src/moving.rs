//! Попиксельная проверка движущегося и мерцания: прошлый кадр переносится ответом картинки на текущий,
//! и смотрится, что осталось в разности.
//!
//! * Шум разности оценивается устойчиво (MAD) по согласным плиткам, поэтому движущиеся предметы
//!   (выбросы) оценку не раздувают.
//! * Блок `block_side × block_side` «движется», если средний |остаток| в нём выше порога
//!   `σ · block_threshold_sigmas`. Разность содержит и ошибки совмещения на резких краях, поэтому
//!   доля — верхняя оценка «движущегося».
//! * Мерцание: отношение средних значений СТРОК текущего и перенесённого прошлого кадра. Содержимое
//!   сцены после переноса сокращается, остаётся изменение яркости строк между кадрами — полосы
//!   света от сети. Мера — размах (p98 − p2) отношения, нормированного на общее усиление кадров.

use camera_motion::TargetToReference;
use camera_motion::image_align::{LumaLevel, TileMatch, TileState, WarpedLevel, warp_reference_onto_target};
use serde::Serialize;

use crate::settings::MovingSettings;
use crate::stats::{Quantiles, quantile};

/// Итог проверки пары.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct MovingMeasure {
    /// σ шума разности (единицы яркости уровня 0), после нижней границы настроек.
    pub noise_sigma: f64,
    /// Сколько блоков проверено.
    pub blocks_checked: u32,
    /// Доля блоков, где остаток выше порога.
    pub moving_block_share: f64,
    /// Общее усиление «текущий / перенесённый прошлый» (экспозиция и автоэкспозиция).
    pub gain: f64,
    /// Размах отношения строк, доля от 1.
    pub row_swing: Option<f64>,
}

/// Почему проверка пары невозможна.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MovingFailure {
    /// После переноса в кадр попало слишком мало пикселей.
    TooFewValidPixels,
    /// Яркость перенесённого кадра нулевая: усиление не определено.
    NoSignal,
}

/// Ответ картинки для пары: перенос «цель → опорный» и плитки, по которым он посчитан (плитки нужны
/// только чтобы оценить шум по согласным; пусто — шум по всем пикселям).
#[derive(Debug, Clone, Copy)]
pub struct AlignedPair<'a> {
    pub transform: &'a TargetToReference,
    pub tiles: &'a [TileMatch],
}

/// Устойчивая σ по MAD (1,4826·медиана|x − медиана|) значений.
fn mad_sigma(mut values: Vec<f32>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let middle = values.len() / 2;
    let median = *values.select_nth_unstable_by(middle, f32::total_cmp).1;
    let mut deviations: Vec<f32> = values.iter().map(|value| (value - median).abs()).collect();
    let deviation_middle = deviations.len() / 2;
    let mad = *deviations.select_nth_unstable_by(deviation_middle, f32::total_cmp).1;
    Some(1.4826 * f64::from(mad))
}

/// Общее усиление «текущий / перенесённый»: МЕДИАНА отношений по прореженным пикселям, чтобы движущийся
/// предмет (меняющий суммы) усиление не сдвигал. Тёмные пиксели (< четверти среднего) в отношение
/// не идут: там отношение — в основном шум.
fn robust_gain(target: &[f32], warped: &WarpedLevel, stride: usize) -> Option<f64> {
    let inside: Vec<f64> = warped
        .samples
        .iter()
        .filter_map(|sample| sample.value())
        .map(f64::from)
        .collect();
    if inside.is_empty() {
        return None;
    }
    let dark_limit = 0.25 * inside.iter().sum::<f64>() / inside.len() as f64;
    if dark_limit <= 0.0 {
        return None;
    }
    let ratios: Vec<f64> = target
        .iter()
        .zip(&warped.samples)
        .step_by(stride.max(1))
        .filter_map(|(target_value, sample)| sample.value().map(|warped_value| (target_value, warped_value)))
        .filter(|(_, warped_value)| f64::from(*warped_value) > dark_limit)
        .map(|(target_value, warped_value)| f64::from(*target_value) / f64::from(warped_value))
        .collect();
    crate::stats::median(&ratios).filter(|gain| *gain > 0.0)
}

/// Разность `текущий − перенесённый·усиление` там, где перенос внутри прошлого кадра (`None` — вне).
struct DifferenceField {
    differences: Vec<Option<f32>>,
    warped: WarpedLevel,
    gain: f64,
}

fn difference_field(
    reference: &LumaLevel,
    target: &LumaLevel,
    transform: &TargetToReference,
    stride: usize,
) -> Result<DifferenceField, MovingFailure> {
    // Общий перенос модуля движения: то же правило края, что у самого совмещения (своей копии нет).
    let warped = warp_reference_onto_target(reference, target, transform);
    let valid = warped.samples.iter().filter(|sample| sample.value().is_some()).count();
    if valid < target.pixels.len() / 4 {
        return Err(MovingFailure::TooFewValidPixels);
    }
    let gain = robust_gain(&target.pixels, &warped, stride).ok_or(MovingFailure::NoSignal)?;
    let differences = target
        .pixels
        .iter()
        .zip(&warped.samples)
        .map(|(target_value, sample)| {
            sample
                .value()
                .map(|warped_value| (f64::from(*target_value) - gain * f64::from(warped_value)) as f32)
        })
        .collect();
    Ok(DifferenceField {
        differences,
        warped,
        gain,
    })
}

/// σ шума разности по пикселям согласных плиток (или по всем, если плиток нет).
fn noise_sigma(
    field: &DifferenceField,
    target: &LumaLevel,
    tiles: &[TileMatch],
    grid: (u32, u32),
    stride: usize,
) -> f64 {
    let (columns, rows) = (grid.0 as usize, grid.1 as usize);
    let tile_is_inlier = |column: usize, row: usize| match tiles.get(row * columns + column) {
        Some(tile) if tiles.len() == columns * rows => matches!(tile.state, TileState::Inlier { .. }),
        _ => true,
    };
    let width = target.width as usize;
    let mut samples = Vec::new();
    for (position, difference) in field.differences.iter().enumerate().step_by(stride.max(1)) {
        let (column, row) = (position % width, position / width);
        let tile_column = (column * columns / width).min(columns - 1);
        let tile_row = (row * rows / target.height as usize).min(rows - 1);
        if let Some(difference) = difference
            && difference.is_finite()
            && tile_is_inlier(tile_column, tile_row)
        {
            samples.push(*difference);
        }
    }
    mad_sigma(samples).unwrap_or(0.0)
}

/// Доля блоков с остатком выше порога и число проверенных блоков.
fn moving_blocks(field: &DifferenceField, target: &LumaLevel, settings: &MovingSettings, threshold: f64) -> (u32, u32) {
    let side = settings.block_side.max(1);
    let (width, height) = (target.width as usize, target.height as usize);
    let (mut checked, mut moving) = (0u32, 0u32);
    for block_row in 0..height / side {
        for block_column in 0..width / side {
            let (mut sum, mut valid) = (0.0f64, 0usize);
            for row in block_row * side..(block_row + 1) * side {
                for column in block_column * side..(block_column + 1) * side {
                    if let Some(difference) = field.differences[row * width + column] {
                        sum += f64::from(difference.abs());
                        valid += 1;
                    }
                }
            }
            if (valid as f64) < settings.min_block_valid_fraction * (side * side) as f64 {
                continue;
            }
            checked += 1;
            if sum / valid as f64 > threshold {
                moving += 1;
            }
        }
    }
    (checked, moving)
}

/// Размах отношения средних значений строк текущего и перенесённого кадров (после общего усиления).
fn row_swing(field: &DifferenceField, target: &LumaLevel, settings: &MovingSettings) -> Option<f64> {
    let width = target.width as usize;
    let mut ratios = Vec::with_capacity(target.height as usize);
    for row in 0..target.height as usize {
        let (mut target_sum, mut warped_sum, mut valid) = (0.0f64, 0.0f64, 0usize);
        for column in 0..width {
            if let Some(warped) = field.warped.samples[row * width + column].value() {
                target_sum += f64::from(target.pixels[row * width + column]);
                warped_sum += f64::from(warped);
                valid += 1;
            }
        }
        // Строки, где перенесённого кадра почти нет или он тёмный, отношение испортили бы.
        if valid >= width / 2 && warped_sum > 0.0 {
            ratios.push(target_sum / warped_sum / field.gain - 1.0);
        }
    }
    if Quantiles::of(&ratios).count < settings.min_rows_for_swing {
        return None;
    }
    let (low, high) = (
        quantile(&ratios, settings.swing_low_quantile)?,
        quantile(&ratios, 1.0 - settings.swing_low_quantile)?,
    );
    Some(high - low)
}

/// Проверяет пару: перенос и плитки — ответ картинки `aligned`; сетка плиток — `grid` (столбцы, строки).
pub fn measure_moving(
    reference: &LumaLevel,
    target: &LumaLevel,
    aligned: AlignedPair<'_>,
    grid: (u32, u32),
    settings: &MovingSettings,
) -> Result<MovingMeasure, MovingFailure> {
    let field = difference_field(reference, target, aligned.transform, settings.noise_sample_stride)?;
    let sigma =
        noise_sigma(&field, target, aligned.tiles, grid, settings.noise_sample_stride).max(settings.noise_floor);
    let (checked, moving) = moving_blocks(&field, target, settings, sigma * settings.block_threshold_sigmas);
    if checked == 0 {
        return Err(MovingFailure::TooFewValidPixels);
    }
    Ok(MovingMeasure {
        noise_sigma: sigma,
        blocks_checked: checked,
        moving_block_share: f64::from(moving) / f64::from(checked),
        gain: field.gain,
        row_swing: row_swing(&field, target, settings),
    })
}

#[cfg(test)]
#[path = "moving_tests.rs"]
mod moving_tests;
