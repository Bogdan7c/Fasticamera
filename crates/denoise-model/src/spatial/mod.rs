//! CPU-эталон пространственного слоя шумодава (план `denoise`, сессия 06).
//!
//! Пространственный слой не имеет памяти между кадрами: чистит текущий кадр с учётом модели шума
//! и карты накопления временного слоя (`N` кадров в точке).

pub mod bilateral;
pub mod cell_transform;
pub mod chroma_half;
pub mod count_input;
pub mod luma_chroma;
pub mod params;
#[cfg(test)]
mod spatial_tests;
pub mod variant;
pub mod wavelet;

use crate::anchored::ByteCount;
use crate::driver::FrameInput;
use crate::memory::{FramePart, GeometryMismatch};
use crate::noise_thresholds::NoiseThresholds;
use crate::plane::MosaicPlane;

pub use count_input::{SpatialBypassReason, SpatialCountInput, SpatialCountKind, SpatialOutcome};
pub use params::{
    ChromaStrength, DetailPreserve, FreshBoost, InvalidSpatialKnob, LumaStrength, ShadowBoost, SpatialKnob,
    SpatialParams, SpatialShadowLevel, count_noise_scale, effective_count, fresh_multiplier, shadow_multiplier,
};
pub use variant::SpatialVariant;

/// Ошибка выполнения пространственного слоя на CPU.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpatialError {
    #[error(transparent)]
    Geometry(#[from] GeometryMismatch),
    #[error("пространственный слой требует чётных сторон плоскости 2×2, получено {width}×{height}")]
    OddPlaneExtent { width: u32, height: u32 },
    #[error(
        "размер карты накопления ({actual_w}×{actual_h} ячеек, {actual_len} байт) не совпадает с кадром ({expected_w}×{expected_h})"
    )]
    CountMapMismatch {
        expected_w: u32,
        expected_h: u32,
        actual_w: u32,
        actual_h: u32,
        actual_len: usize,
    },
}

/// Извлечь эффективное число кадров для ячейки `(cx, cy)` из [`SpatialCountInput`].
#[inline]
pub fn cell_effective_count(counts: SpatialCountInput<'_>, cx: u32, cy: u32, cell_width: u32) -> f32 {
    match counts {
        SpatialCountInput::SingleFrame | SpatialCountInput::Missing => 1.0,
        SpatialCountInput::CellByteCounts { counts, .. } => {
            let decoded = ByteCount::decode(counts[cy as usize * cell_width as usize + cx as usize]);
            effective_count(decoded.frames)
        }
    }
}

/// Общая обёртка проверки границ/пропуска/силы над любым пространственным фильтром ячейки 2×2.
pub(crate) fn run_spatial_with_filter<F>(
    input: &FrameInput<'_>,
    noise: &NoiseThresholds,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
    filter: F,
) -> Result<(MosaicPlane, SpatialOutcome), SpatialError>
where
    F: FnOnce(
        &FrameInput<'_>,
        &crate::noise_thresholds::SampleNoise,
        SpatialCountInput<'_>,
        &SpatialParams,
    ) -> Result<MosaicPlane, SpatialError>,
{
    let geometry = *input.mosaic.geometry();
    if input.gains.geometry() != &geometry {
        return Err(SpatialError::Geometry(GeometryMismatch { part: FramePart::Gains }));
    }
    if input.clip.geometry() != &geometry {
        return Err(SpatialError::Geometry(GeometryMismatch { part: FramePart::Clip }));
    }
    if !geometry.width().is_multiple_of(2) || !geometry.height().is_multiple_of(2) {
        return Err(SpatialError::OddPlaneExtent {
            width: geometry.width(),
            height: geometry.height(),
        });
    }
    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    if let SpatialCountInput::CellByteCounts {
        counts: bytes,
        cell_width,
        cell_height,
    } = counts
        && (cell_width != cw || cell_height != ch || bytes.len() != (cw as usize * ch as usize))
    {
        return Err(SpatialError::CountMapMismatch {
            expected_w: cw,
            expected_h: ch,
            actual_w: cell_width,
            actual_h: cell_height,
            actual_len: bytes.len(),
        });
    }

    let sample_noise = match noise {
        NoiseThresholds::Ready(model) => model,
        NoiseThresholds::Unavailable(reason) => {
            return Ok((
                input.mosaic.clone(),
                SpatialOutcome::Bypassed(SpatialBypassReason::NoNoiseModel(*reason)),
            ));
        }
    };
    let count_source = match counts {
        SpatialCountInput::Missing => {
            return Ok((
                input.mosaic.clone(),
                SpatialOutcome::Bypassed(SpatialBypassReason::NoCountMap),
            ));
        }
        SpatialCountInput::SingleFrame => SpatialCountKind::SingleFrame,
        SpatialCountInput::CellByteCounts { .. } => SpatialCountKind::AccumulationMap,
    };
    if params.is_zero_strength() {
        return Ok((
            input.mosaic.clone(),
            SpatialOutcome::Bypassed(SpatialBypassReason::ZeroStrength),
        ));
    }

    let output = filter(input, sample_noise, counts, params)?;
    Ok((output, SpatialOutcome::Applied { count_source }))
}

/// Выполнить один кадр пространственного слоя на CPU.
pub fn run_spatial_frame(
    variant: SpatialVariant,
    input: &FrameInput<'_>,
    noise: &NoiseThresholds,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
) -> Result<(MosaicPlane, SpatialOutcome), SpatialError> {
    run_spatial_with_filter(input, noise, counts, params, |inp, sample_noise, c, p| match variant {
        SpatialVariant::Wavelet => wavelet::run_wavelet(inp, sample_noise, c, p),
        SpatialVariant::LumaChroma => luma_chroma::run_luma_chroma(inp, sample_noise, c, p),
        SpatialVariant::Bilateral => bilateral::run_bilateral(inp, sample_noise, c, p),
        SpatialVariant::ChromaOnlyHalfRes => chroma_half::run_chroma_only_half_res(inp, sample_noise, c, p),
    })
}
