//! Граница общей подгонки по плиткам для внешних исполнителей совмещения (GPU-порт `motion-vulkan`).
//!
//! Оставляет `camera-motion` единственным владельцем устойчивой подгонки (перебор троек, Тьюки IRLS,
//! F-критерий аффинная/гомография, ковариационная ошибка и пороги), чтобы GPU-исполнитель не дублировал
//! математику подгонки и не расходился с эталоном.

use crate::answer::ImageFailure;
use crate::config::ImageAlignConfig;
use crate::transform::TargetToReference;
use crate::units::BufferPoint;

use super::alignment::{
    MIN_TILE_SIDE_LEVEL_PX as ALIGN_MIN_TILE_SIDE_LEVEL_PX, OVERESTIMATE_RATIO as ALIGN_OVERESTIMATE_RATIO,
    REFERENCE_TEXTURE_SHARE as ALIGN_REFERENCE_TEXTURE_SHARE, correction_needs_refinement, rebase_onto_original_seed,
    residual_noise_caps,
};
use super::alignment_summary::summarize;
use super::global_fit::FrameNormalization;
use super::texture::NOISE_FLOOR;
use super::tile_flow::{
    GAIN_RANGE as FLOW_GAIN_RANGE, MAX_SETTLING_OSCILLATION_LEVEL_PX as FLOW_MAX_SETTLING_OSCILLATION_LEVEL_PX,
    MAX_STEP_LEVEL_PX as FLOW_MAX_STEP_LEVEL_PX, MIN_VISIBLE_SHARE as FLOW_MIN_VISIBLE_SHARE,
};
use super::{ImageFit, MosaicOrigin};

pub use super::alignment::{
    MeasurementOutcome as TileMeasurementOutcome, TileMeasurement as TileMeasurementInput,
    UnstableTile as TileUnstableReason,
};
pub use super::tile_grid::{TileBounds, TileCell, TileGrid};

/// Наименьшая сторона плитки на самом грубом уровне, пиксели уровня.
pub const MIN_TILE_SIDE_LEVEL_PX: usize = ALIGN_MIN_TILE_SIDE_LEVEL_PX;
/// Доля порога фактуры опорного кадра в точке подсказки.
pub const REFERENCE_TEXTURE_SHARE: f64 = ALIGN_REFERENCE_TEXTURE_SHARE;
/// Порог превышения однокадровой оценки шума над остаточной оценкой для применения потолка.
pub const OVERESTIMATE_RATIO: f64 = ALIGN_OVERESTIMATE_RATIO;
/// Наибольший размах качания вокруг излома при развороте шага, пиксели уровня.
pub const MAX_SETTLING_OSCILLATION_LEVEL_PX: f64 = FLOW_MAX_SETTLING_OSCILLATION_LEVEL_PX;
/// Наибольшая длина шага уточнения на уровне, пиксели уровня.
pub const MAX_STEP_LEVEL_PX: f64 = FLOW_MAX_STEP_LEVEL_PX;
/// Наименьшая доля видимых пикселей плитки в опорном кадре.
pub const MIN_VISIBLE_SHARE: f64 = FLOW_MIN_VISIBLE_SHARE;
/// Допустимый диапазон яркостного усиления плитки.
pub const GAIN_RANGE: (f64, f64) = FLOW_GAIN_RANGE;

/// Нижняя граница оценки шума плитки на уровне 0 (сумма четырёх целых отсчётов).
pub const BASE_NOISE_FLOOR: f64 = NOISE_FLOOR;

/// Описание уровня 0 кадра цели для нормировки координат общей подгонки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameBounds {
    pub width: u32,
    pub height: u32,
    pub buffer_px_per_pixel: f64,
    pub origin: MosaicOrigin,
}

impl FrameBounds {
    pub(super) fn normalization(self) -> FrameNormalization {
        if self.width == 0 || self.height == 0 {
            return FrameNormalization {
                center: BufferPoint::new(0.0, 0.0),
                half_extent_px: 1.0,
            };
        }
        let origin_x = f64::from(self.origin.left);
        let origin_y = f64::from(self.origin.top);
        let scale = self.buffer_px_per_pixel;
        let first = BufferPoint::new(origin_x + 0.5 * scale, origin_y + 0.5 * scale);
        let last = BufferPoint::new(
            origin_x + (f64::from(self.width - 1) + 0.5) * scale,
            origin_y + (f64::from(self.height - 1) + 0.5) * scale,
        );
        let half_extent = 0.5 * f64::from(self.width.max(self.height)) * scale;
        FrameNormalization {
            center: BufferPoint::new(0.5 * (first.x + last.x), 0.5 * (first.y + last.y)),
            half_extent_px: half_extent.max(1.0),
        }
    }
}

/// Устойчивая общая подгонка и сборка [`ImageFit`] по измерениям всех плиток сетки.
pub fn summarize_tile_measurements(
    grid: TileGrid,
    frame: FrameBounds,
    seed: &TargetToReference,
    measurements: &[TileMeasurementInput],
    config: &ImageAlignConfig,
) -> Result<ImageFit, ImageFailure> {
    config.validate().map_err(ImageFailure::InvalidSettings)?;
    summarize(grid, frame.normalization(), seed, measurements, config)
}

/// Требуется ли вторая ступень уточнения по величине поправки к подсказке.
pub fn fit_needs_refinement(first: &ImageFit, seed: &TargetToReference) -> bool {
    correction_needs_refinement(first, seed)
}

/// Переводит сдвиги плиток второй ступени (посчитанной от `refined_seed`) в систему исходной подсказки.
pub fn rebase_fit_onto_seed(
    second: ImageFit,
    refined_seed: &TargetToReference,
    original_seed: &TargetToReference,
) -> ImageFit {
    rebase_onto_original_seed(second, refined_seed, original_seed)
}

/// Потолки шума плиток для второй ступени там, где оценка по одному кадру приняла фактуру за шум.
pub fn compute_residual_noise_caps(measurements: &[TileMeasurementInput]) -> Vec<Option<f64>> {
    residual_noise_caps(measurements)
}
