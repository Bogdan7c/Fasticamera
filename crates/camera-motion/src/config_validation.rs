//! Проверка настроек модуля движения. Настройки читаются из файла, поэтому нелепое значение — не
//! паника и не «тихо поправленное» число, а различимая ошибка с именем настройки.
//!
//! Что считается нелепым и почему:
//! * ноль итераций на уровень — плитка не сделала бы ни шага и была бы «измерена» со сдвигом подсказки;
//! * сетка меньше 2×2 — согласные плитки обязаны лежать в двух строках и двух столбцах, иначе поправка
//!   по другой оси не определена: при сетке 1×N картинка отказывала бы всегда «по вине сцены»;
//! * неположительные пороги (`min_tile_information`, сходимость, выбросы, пол остатка, значимость) —
//!   ровные плитки прошли бы как фактурные, итерации не сходились бы никогда и т.п.;
//! * минимумы согласных ниже 4 (аффинная, 6 параметров) и 5 (гомография, 8) — степеней свободы на остаток
//!   не осталось бы, и «ошибка 0» была бы ложью.

use std::time::Duration;

use crate::config::{GyroConfig, GyroOnlyError, ImageAlignConfig, MotionConfig, MotionLimits};
use crate::gyro::MAX_ROLLING_SHUTTER_BANDS;

/// Наименьший разрешённый `min_affine_inliers`: 6 параметров, нужен запас хотя бы в одну степень свободы.
pub const MIN_AFFINE_INLIERS: u32 = 4;
/// Наименьший разрешённый `min_perspective_inliers`: 8 параметров, нужен запас хотя бы в одну степень.
pub const MIN_PERSPECTIVE_INLIERS: u32 = 5;
/// Наименьший разрешённый `min_translation_inliers`: 2 параметра, нужен запас хотя бы в 3 согласные плитки.
pub const MIN_TRANSLATION_INLIERS: u32 = 3;
/// Наименьшая сетка плиток по каждой оси (согласные обязаны занимать две строки и два столбца).
pub const MIN_TILE_GRID_SIDE: u32 = 2;

/// Числовая настройка совмещения, которая обязана быть положительным числом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositiveImageSetting {
    ConvergencePx,
    OutlierThresholdPx,
    MinTileInformation,
    PerspectiveSignificanceRatio,
    ResidualNoiseFloorPx,
}

/// Настройки совмещения по картинке непригодны.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImageAlignConfigError {
    #[error("уровень окончания {finest_level} вне пирамиды из {levels} уровней")]
    FinestLevelOutsidePyramid { finest_level: u32, levels: u32 },
    #[error("сетка плиток {columns}×{rows} меньше {MIN_TILE_GRID_SIDE}×{MIN_TILE_GRID_SIDE}")]
    TileGridTooCoarse { columns: u32, rows: u32 },
    #[error("ноль итераций уточнения на уровень: плитка не сделала бы ни шага")]
    NoIterations,
    #[error("настройка {setting:?} должна быть положительным числом")]
    NotPositive { setting: PositiveImageSetting },
    #[error("доля согласных плиток должна лежать в (0, 1]")]
    InlierShareOutOfRange,
    #[error("минимум согласных для аффинной {configured} меньше {MIN_AFFINE_INLIERS}")]
    TooFewAffineInliers { configured: u32 },
    #[error("минимум согласных для гомографии {configured} меньше {MIN_PERSPECTIVE_INLIERS}")]
    TooFewPerspectiveInliers { configured: u32 },
    #[error("минимум согласных для переноса {configured} меньше {MIN_TRANSLATION_INLIERS}")]
    TooFewTranslationInliers { configured: u32 },
    #[error("множитель заявляемой ошибки должен быть конечным числом не меньше 1")]
    ExpectedErrorGainBelowOne,
}

/// Какое правило ошибки «только гироскоп» неверно.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GyroOnlyRule {
    WithoutStabilization,
    WithStabilization,
}

/// Настройки модуля движения непригодны.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MotionConfigError {
    #[error("допуск дыры гироскопа нулевой: дырой была бы любая пара показаний")]
    ZeroGyroGap,
    #[error("число полос перекоса затвора {configured} вне 1…{MAX_ROLLING_SHUTTER_BANDS}")]
    RollingShutterBandsOutOfRange { configured: u32 },
    #[error("предел сдвига середины кадра должен быть положительным числом")]
    NonPositiveCenterShiftLimit,
    #[error("предел смаза за выдержку должен быть положительным числом")]
    NonPositiveExposureBlurLimit,
    #[error("предел смаза при OIS за выдержку должен быть положительным числом")]
    NonPositiveOisExposureBlurLimit,
    #[error("правило ошибки «только гироскоп» ({rule:?}): пол и доля — неотрицательные числа")]
    InvalidGyroOnlyError { rule: GyroOnlyRule },
    #[error("совмещение по картинке: {0}")]
    Image(#[from] ImageAlignConfigError),
}

impl MotionConfig {
    /// Проверяет все настройки модуля.
    pub fn validate(&self) -> Result<(), MotionConfigError> {
        self.gyro.validate()?;
        self.image.validate()?;
        self.limits.validate()
    }
}

impl GyroConfig {
    /// Проверяет настройки гироскопа.
    pub fn validate(&self) -> Result<(), MotionConfigError> {
        if self.max_gap == Duration::ZERO {
            return Err(MotionConfigError::ZeroGyroGap);
        }
        if !(1..=MAX_ROLLING_SHUTTER_BANDS).contains(&self.rolling_shutter_bands) {
            return Err(MotionConfigError::RollingShutterBandsOutOfRange {
                configured: self.rolling_shutter_bands,
            });
        }
        Ok(())
    }
}

impl MotionLimits {
    /// Проверяет пределы ответа.
    pub fn validate(&self) -> Result<(), MotionConfigError> {
        if !is_positive(self.max_center_shift_px) {
            return Err(MotionConfigError::NonPositiveCenterShiftLimit);
        }
        if !is_positive(self.max_exposure_blur_px) {
            return Err(MotionConfigError::NonPositiveExposureBlurLimit);
        }
        if !is_positive(self.ois_max_exposure_blur_px) {
            return Err(MotionConfigError::NonPositiveOisExposureBlurLimit);
        }
        let rules = [
            (self.gyro_only_without_stabilization, GyroOnlyRule::WithoutStabilization),
            (self.gyro_only_with_stabilization, GyroOnlyRule::WithStabilization),
        ];
        for (error_rule, rule) in rules {
            if !error_rule.is_valid() {
                return Err(MotionConfigError::InvalidGyroOnlyError { rule });
            }
        }
        Ok(())
    }
}

impl GyroOnlyError {
    /// Пол и доля — конечные неотрицательные числа.
    fn is_valid(&self) -> bool {
        let non_negative = |value: f64| value.is_finite() && value >= 0.0;
        non_negative(self.floor_px) && non_negative(self.share_of_predicted_shift)
    }
}

impl ImageAlignConfig {
    /// Проверяет настройки совмещения по картинке.
    pub fn validate(&self) -> Result<(), ImageAlignConfigError> {
        if self.finest_level >= self.levels {
            return Err(ImageAlignConfigError::FinestLevelOutsidePyramid {
                finest_level: self.finest_level,
                levels: self.levels,
            });
        }
        if self.tile_columns < MIN_TILE_GRID_SIDE || self.tile_rows < MIN_TILE_GRID_SIDE {
            return Err(ImageAlignConfigError::TileGridTooCoarse {
                columns: self.tile_columns,
                rows: self.tile_rows,
            });
        }
        if self.max_iterations_per_level == 0 {
            return Err(ImageAlignConfigError::NoIterations);
        }
        self.validate_positive_numbers()?;
        if !(self.min_inlier_share > 0.0 && self.min_inlier_share <= 1.0) {
            return Err(ImageAlignConfigError::InlierShareOutOfRange);
        }
        if self.min_affine_inliers < MIN_AFFINE_INLIERS {
            return Err(ImageAlignConfigError::TooFewAffineInliers {
                configured: self.min_affine_inliers,
            });
        }
        if self.min_perspective_inliers < MIN_PERSPECTIVE_INLIERS {
            return Err(ImageAlignConfigError::TooFewPerspectiveInliers {
                configured: self.min_perspective_inliers,
            });
        }
        if self.min_translation_inliers < MIN_TRANSLATION_INLIERS {
            return Err(ImageAlignConfigError::TooFewTranslationInliers {
                configured: self.min_translation_inliers,
            });
        }
        // Меньше 1 значило бы заявлять ошибку меньше той, что даёт сама ковариация.
        if !(self.expected_error_gain.is_finite() && self.expected_error_gain >= 1.0) {
            return Err(ImageAlignConfigError::ExpectedErrorGainBelowOne);
        }
        Ok(())
    }

    /// Пороги, которые обязаны быть положительными числами.
    fn validate_positive_numbers(&self) -> Result<(), ImageAlignConfigError> {
        let settings = [
            (self.convergence_px, PositiveImageSetting::ConvergencePx),
            (self.outlier_threshold_px, PositiveImageSetting::OutlierThresholdPx),
            (self.min_tile_information, PositiveImageSetting::MinTileInformation),
            (
                self.perspective_significance_ratio,
                PositiveImageSetting::PerspectiveSignificanceRatio,
            ),
            (self.residual_noise_floor_px, PositiveImageSetting::ResidualNoiseFloorPx),
        ];
        match settings.into_iter().find(|&(value, _)| !is_positive(value)) {
            Some((_, setting)) => Err(ImageAlignConfigError::NotPositive { setting }),
            None => Ok(()),
        }
    }
}

/// Конечное число больше нуля (NaN и бесконечность — нет).
fn is_positive(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

#[cfg(test)]
#[path = "config_validation_tests.rs"]
mod config_validation_tests;
