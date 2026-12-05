//! Итог совмещения по измерениям плиток: общая подгонка, правила допуска, состояния плиток,
//! честный остаток и ожидаемая ошибка переноса.

use crate::answer::{ImageEvidence, ImageFailure};
use crate::config::ImageAlignConfig;
use crate::transform::TargetToReference;
use crate::units::{BufferPoint, PixelDistance};

use super::alignment::{MeasurementOutcome, TileMeasurement};
use super::global_fit::{
    FrameNormalization, ModelSelection, RobustFit, TileObservation, fit_robust_correction, fit_translation_correction,
};
use super::normal_equations::CorrectionUncertainty;
use super::tile_grid::{TileCell, TileGrid};
use super::{ImageFit, TileMatch, TileState};

/// Вес плитки в общей подгонке относительно медианного: ограничивает влияние одной «слишком
/// уверенной» плитки (на деле ошибка плитки не только шум, но и неточность билинейного чтения).
const WEIGHT_RELATIVE_RANGE: (f64, f64) = (0.1, 10.0);

/// Неопределённость ответа картинки: поправка задана в координатах опорного кадра поверх `seed`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct FitUncertainty {
    seed: TargetToReference,
    correction: CorrectionUncertainty,
    /// Пол ошибки, пиксели буфера (`ImageAlignConfig::residual_noise_floor_px`).
    noise_floor_px: f64,
    /// Множитель к ковариационной ошибке (`ImageAlignConfig::expected_error_gain`).
    gain: f64,
    /// Ответ на случай вырожденной системы: разброс одной плитки (заведомо не меньше ошибки переноса).
    tile_scatter: PixelDistance,
}

impl FitUncertainty {
    /// Ожидаемая ошибка переноса в точке цели, пиксели буфера (не меньше пола).
    pub(super) fn expected_error_at(&self, target_point: BufferPoint) -> PixelDistance {
        let reference_point = self.seed.map(target_point);
        match self.correction.standard_error_px_at(reference_point) {
            Some(error) => PixelDistance((error * self.gain).max(self.noise_floor_px)),
            None => self.tile_scatter,
        }
    }
}

/// Общая подгонка по измеренным плиткам и сборка итога.
pub(super) fn summarize(
    grid: TileGrid,
    frame: FrameNormalization,
    seed: &TargetToReference,
    measurements: &[TileMeasurement],
    config: &ImageAlignConfig,
) -> Result<ImageFit, ImageFailure> {
    let total_tiles = grid.tile_count() as u32;
    let measured = collect_observations(measurements, seed);
    let observations: Vec<TileObservation> = measured.iter().map(|&(_, observation)| observation).collect();
    let usable_tiles = observations.len() as u32;
    let too_few = |inliers: u32| ImageFailure::TooFewInliers {
        inliers,
        usable: usable_tiles,
        total: total_tiles,
    };

    let selection = ModelSelection {
        min_perspective_inliers: config.min_perspective_inliers as usize,
        significance_ratio: config.perspective_significance_ratio,
        noise_floor_px: config.residual_noise_floor_px,
    };
    // Сначала пробуем полную 6/8-DOF модель (требует обеих осей и минимума аффинных плиток); если сцена
    // дала лишь узкую полосу фактуры или 3–5 плиток, падаем на честный 2-DOF перенос `(tx, ty)`.
    let full_fit = fit_robust_correction(&observations, frame, config.outlier_threshold_px, selection);
    let mut best_rejected_inliers: u32 = 0;
    let fit = if let Some(candidate) = full_fit {
        let inlier_cells = inlier_cells_of(&measured, &candidate);
        let inliers = inlier_cells.len();
        best_rejected_inliers = best_rejected_inliers.max(inliers as u32);
        if inliers >= required_inliers(measurements, config) && cells_span_both_axes(&inlier_cells) {
            Some(candidate)
        } else {
            None
        }
    } else {
        None
    };
    let fit = match fit {
        Some(accepted) => accepted,
        None if config.allow_translation_fallback => {
            let translation_fit =
                fit_translation_correction(&observations, frame, config.outlier_threshold_px, selection)
                    .ok_or_else(|| too_few(best_rejected_inliers))?;
            let inliers = count_inliers(&translation_fit);
            if inliers < required_translation_inliers(measurements, config) {
                return Err(too_few(best_rejected_inliers.max(inliers as u32)));
            }
            translation_fit
        }
        None => return Err(too_few(best_rejected_inliers)),
    };
    let inlier_tiles = count_inliers(&fit);

    let tiles = build_tile_matches(measurements, &fit)?;
    let residual = PixelDistance(honest_residual(&fit, config.residual_noise_floor_px));
    Ok(ImageFit {
        transform: seed.then(&fit.correction.as_transform()),
        tiles,
        evidence: ImageEvidence {
            total_tiles,
            usable_tiles,
            inlier_tiles: inlier_tiles as u32,
            residual,
        },
        uncertainty: FitUncertainty {
            seed: *seed,
            correction: fit.uncertainty,
            noise_floor_px: config.residual_noise_floor_px,
            gain: config.expected_error_gain,
            tile_scatter: residual,
        },
    })
}

/// Сколько согласных плиток нужно: доля от «измерявшихся» (измеренных и не измерившихся — такая плитка
/// чаще всего движущийся предмет, она обязана остаться в знаменателе; ушедшие за край кадра на быстрой
/// панораме и плитки без фактуры законны и в знаменатель не входят) и не меньше минимума для аффинной
/// модели из настроек (настройки проверены: минимум не меньше 4).
pub(super) fn required_inliers(measurements: &[TileMeasurement], config: &ImageAlignConfig) -> usize {
    required_inliers_with_floor(measurements, config, config.min_affine_inliers as usize)
}

/// Сколько согласных плиток нужно для запасного 2-DOF переноса: та же доля от «измерявшихся»,
/// но с полом `min_translation_inliers` (по умолчанию 3).
pub(super) fn required_translation_inliers(measurements: &[TileMeasurement], config: &ImageAlignConfig) -> usize {
    required_inliers_with_floor(measurements, config, config.min_translation_inliers as usize)
}

fn required_inliers_with_floor(measurements: &[TileMeasurement], config: &ImageAlignConfig, floor: usize) -> usize {
    let attempted = measurements
        .iter()
        .filter(|measurement| {
            matches!(
                measurement.outcome,
                MeasurementOutcome::Measured { .. } | MeasurementOutcome::Unstable(_)
            )
        })
        .count();
    let by_share = (config.min_inlier_share * attempted as f64).ceil() as usize;
    by_share.max(floor)
}

fn inlier_cells_of(measured: &[(TileCell, TileObservation)], fit: &RobustFit) -> Vec<TileCell> {
    measured
        .iter()
        .zip(&fit.is_inlier)
        .filter(|&(_, &is_inlier)| is_inlier)
        .map(|(&(cell, _), _)| cell)
        .collect()
}

fn count_inliers(fit: &RobustFit) -> usize {
    fit.is_inlier.iter().filter(|&&is_inlier| is_inlier).count()
}

/// Согласные плитки должны лежать минимум в двух строках и двух столбцах сетки: иначе (все в одной полосе)
/// поправка по другой оси не определена и на краях кадра «взрывается».
pub(super) fn cells_span_both_axes(cells: &[TileCell]) -> bool {
    let distinct = |key: fn(&TileCell) -> u32| {
        let mut values: Vec<u32> = cells.iter().map(key).collect();
        values.sort_unstable();
        values.dedup();
        values.len()
    };
    distinct(|cell| cell.column) >= 2 && distinct(|cell| cell.row) >= 2
}

/// Измеренные плитки как наблюдения подгонки (с их клеткой); веса — информация, ограниченная вокруг медианы.
fn collect_observations(
    measurements: &[TileMeasurement],
    seed: &TargetToReference,
) -> Vec<(TileCell, TileObservation)> {
    let measured: Vec<(TileCell, BufferPoint, (f64, f64), f64)> = measurements
        .iter()
        .filter_map(|measurement| match measurement.outcome {
            MeasurementOutcome::Measured { offset, confidence } => {
                Some((measurement.cell, measurement.center, offset, confidence))
            }
            MeasurementOutcome::NoTexture(_) | MeasurementOutcome::Unstable(_) | MeasurementOutcome::LeftTheFrame => {
                None
            }
        })
        .collect();
    let mut confidences: Vec<f64> = measured.iter().map(|&(_, _, _, confidence)| confidence).collect();
    confidences.sort_by(f64::total_cmp);
    // Уверенность измеренной плитки не меньше `min_tile_information` (> 0 по проверке настроек).
    let median_confidence = confidences.get(confidences.len() / 2).copied().unwrap_or(1.0);
    measured
        .into_iter()
        .map(|(cell, center, displacement, confidence)| {
            let observation = TileObservation {
                reference_point: seed.map(center),
                displacement,
                weight: (confidence / median_confidence).clamp(WEIGHT_RELATIVE_RANGE.0, WEIGHT_RELATIVE_RANGE.1),
            };
            (cell, observation)
        })
        .collect()
}

/// Состояния плиток: измеренные получают остаток подгонки (в том же порядке, что наблюдения).
/// Число измеренных обязано совпасть с числом остатков подгонки — иначе это нарушение инварианта, и
/// честный исход — отказ картинки, а не тихие нули.
fn build_tile_matches(measurements: &[TileMeasurement], fit: &RobustFit) -> Result<Vec<TileMatch>, ImageFailure> {
    let measured_count = measurements
        .iter()
        .filter(|measurement| matches!(measurement.outcome, MeasurementOutcome::Measured { .. }))
        .count();
    if measured_count != fit.residuals_px.len() || measured_count != fit.is_inlier.len() {
        return Err(ImageFailure::TooFewInliers {
            inliers: 0,
            usable: measured_count as u32,
            total: measurements.len() as u32,
        });
    }
    let mut fitted = fit.residuals_px.iter().zip(&fit.is_inlier);
    let tiles = measurements
        .iter()
        .map(|measurement| {
            let state = match measurement.outcome {
                MeasurementOutcome::NoTexture(missing_in) => TileState::NoTexture(missing_in),
                MeasurementOutcome::LeftTheFrame => TileState::LeftTheFrame,
                MeasurementOutcome::Unstable(kind) => kind.tile_state(),
                MeasurementOutcome::Measured { offset, .. } => {
                    // Длины сверены выше: элемент есть.
                    let (&residual_px, &is_inlier) = fitted.next().unwrap_or((&f64::NAN, &false));
                    if is_inlier {
                        TileState::Inlier {
                            offset_px: offset,
                            residual_px,
                        }
                    } else {
                        TileState::Outlier {
                            offset_px: offset,
                            residual_px,
                        }
                    }
                }
            };
            TileMatch {
                center: measurement.center,
                state,
            }
        })
        .collect();
    Ok(tiles)
}

/// Заявляемый разброс согласных плиток (длина вектора остатка одной плитки), пиксели буфера. Подгонка с
/// `p` параметрами по `n` точкам (2n чисел) подгоняет остатки вниз: при ровно `p/2` точках остаток 0 при
/// любом шуме. Несмещённая оценка дисперсии — по степеням свободы `2n − p`; для длины вектора остатка на
/// плитку это `√(Σr² / (n − p/2))`. Считается по тем же плиткам, по которым посчитана поправка. Снизу
/// ограничено шумовым полом из настроек.
pub(super) fn honest_residual(fit: &RobustFit, noise_floor_px: f64) -> f64 {
    let squares: Vec<f64> = fit
        .residuals_px
        .iter()
        .zip(&fit.is_inlier)
        .filter(|&(_, &is_inlier)| is_inlier)
        .map(|(&residual, _)| residual * residual)
        .collect();
    let free_degrees = squares.len() as f64 - (fit.model.parameter_count() / 2) as f64;
    // Согласных не больше, чем нужно для модели: остаток ничего не говорит — только пол.
    if free_degrees < 1.0 {
        return noise_floor_px;
    }
    (squares.iter().sum::<f64>() / free_degrees).sqrt().max(noise_floor_px)
}

#[cfg(test)]
#[path = "alignment_policy_tests.rs"]
mod alignment_policy_tests;
