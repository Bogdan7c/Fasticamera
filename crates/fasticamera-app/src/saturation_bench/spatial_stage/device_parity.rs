//! Паритет одиночных стадий сессии 06 (`hot_px`, `sp_wav`, `sp_lc`, `sp_bil`) на устройстве.

use denoise_model::hot_pixels::{HotPixelOutcome, HotPixelParams, run_hot_pixel_correction};
use denoise_model::spatial::{SpatialCountInput, SpatialOutcome, SpatialParams, SpatialVariant, run_spatial_frame};
use denoise_model::{BayerLayout, ClipPlane, FrameInput, GainPlane, MosaicPlane, PlaneGeometry, PlaneOrigin};
use denoise_vulkan::{HotPixelGpuOutcome, SpatialGpuOutcome};
use isp_model::cfa::BayerPattern;
use isp_vulkan::plane_meaning::PlaneMeaningFacts;
use isp_vulkan::saturation::{STAGE_PROBE_FRAME_SLOTS, StageParityProbe, StageParityProbeConfig, StageProbeFrame};

use super::adapter::{HotPixelBenchStage, SpatialBenchStage};
use super::recipe::{SpatialBenchKind, SpatialBenchRecipe};
use crate::saturation_bench::bench_stage::BenchStageSetup;
use crate::saturation_bench::stage_parity::{
    MemoryMismatches, ParityCoverage, StageParityOutcome, StageParityRecord, StageParityRequest,
};
use crate::saturation_bench::temporal_stage::facts::noise_thresholds;

/// Допуск сверки одного отсчёта GPU против CPU: `|gpu − cpu| ≤ abs + rel·|cpu|`.
#[derive(Debug, Clone, Copy)]
struct SampleTolerance {
    abs: f32,
    rel: f32,
    label: &'static str,
}

impl SampleTolerance {
    #[inline]
    fn admits(self, gpu: f32, cpu: f32) -> bool {
        (gpu - cpu).abs() <= self.abs + self.rel * cpu.abs()
    }
}

const HOT_TOLERANCE: SampleTolerance = SampleTolerance {
    abs: 2e-5,
    rel: 0.0,
    label: "2e-5",
};
const BILATERAL_TOLERANCE: SampleTolerance = SampleTolerance {
    abs: 2e-4,
    rel: 0.0,
    label: "2e-4",
};
/// Промежуточные буферы `RGBA16F` (10 бит мантиссы) в DN = 1024·x дают относительный шаг квантования
/// ~2⁻¹⁰ ≈ 10⁻³ на проход; в светах с балансом белого и виньетированием (`|cpu| = 2…6`) за 4–5 проходов
/// накапливается до 2–3 ULP, тогда как в тенях и середине допуск `1e-3 + 4e-3·|cpu|` строже плоских `4e-3`.
const FP16_SPATIAL_TOLERANCE: SampleTolerance = SampleTolerance {
    abs: 1e-3,
    rel: 4e-3,
    label: "1e-3 + 4e-3·|cpu| (fp16)",
};

pub fn measure(recipe: &SpatialBenchRecipe, request: &StageParityRequest<'_>) -> StageParityOutcome {
    match run(recipe, request) {
        Ok(record) => StageParityOutcome::Measured(record),
        Err(reason) => StageParityOutcome::Unavailable { reason },
    }
}

fn bayer_layout(pattern: BayerPattern) -> Result<BayerLayout, String> {
    [
        (BayerPattern::RGGB, BayerLayout::Rggb),
        (BayerPattern::GRBG, BayerLayout::Grbg),
        (BayerPattern::GBRG, BayerLayout::Gbrg),
        (BayerPattern::BGGR, BayerLayout::Bggr),
    ]
    .into_iter()
    .find(|(k, _)| *k == pattern)
    .map(|(_, l)| l)
    .ok_or_else(|| format!("раскладка {pattern:?} — не Bayer 2×2"))
}

struct PlaneRef {
    geometry: PlaneGeometry,
    gains: GainPlane,
    clips: ClipPlane,
    clip_levels: Vec<f32>,
}

impl PlaneRef {
    fn from_meaning(meaning: &PlaneMeaningFacts) -> Result<Self, String> {
        let extent = meaning.extent();
        let geometry = PlaneGeometry::new(
            camera_contract::geometry::PixelSize::new(extent.width, extent.height),
            PlaneOrigin { left: 0, top: 0 },
            bayer_layout(meaning.pattern())?,
        )
        .map_err(|e| e.to_string())?;
        let positions = || (0..extent.height).flat_map(move |y| (0..extent.width).map(move |x| (x, y)));
        let gain_vals: Vec<f32> = positions().map(|(x, y)| meaning.sample_gain(x, y)).collect();
        let clip_vals: Vec<f32> = positions().map(|(x, y)| meaning.clip_level(x, y)).collect();
        Ok(Self {
            geometry,
            gains: GainPlane::new(geometry, &gain_vals).map_err(|e| e.to_string())?,
            clips: ClipPlane::new(geometry, &clip_vals).map_err(|e| e.to_string())?,
            clip_levels: clip_vals,
        })
    }
}

fn run(recipe: &SpatialBenchRecipe, request: &StageParityRequest<'_>) -> Result<StageParityRecord, String> {
    let frames = request.frames.clamp(1, 4);
    let probe_config = StageParityProbeConfig {
        frame_size: request.frame_size,
        sequence: request.sequence,
        raw10_row_padding_bytes: 0,
    };
    let setup = BenchStageSetup {
        context: request.context,
        extent: ash::vk::Extent2D {
            width: request.frame_size.width,
            height: request.frame_size.height,
        },
        frame_slots: STAGE_PROBE_FRAME_SLOTS,
    };

    match recipe.kind {
        SpatialBenchKind::HotPixels => {
            let mut stage = HotPixelBenchStage::new(recipe.id, &setup).map_err(|e| e.to_string())?;
            run_frames(request, &probe_config, frames, &mut stage, HOT_TOLERANCE, |s, f, r| {
                let applied = matches!(s.corrector().last_outcome(), HotPixelGpuOutcome::Applied { .. });
                let (cpu, outcome) =
                    run_hot_pixel_correction(r, f, None, &HotPixelParams::default()).map_err(|e| e.to_string())?;
                Ok((applied && matches!(outcome, HotPixelOutcome::Applied { .. }), cpu))
            })
        }
        SpatialBenchKind::Spatial(variant) => {
            let tolerance = match variant {
                SpatialVariant::Bilateral | SpatialVariant::ChromaOnlyHalfRes => BILATERAL_TOLERANCE,
                SpatialVariant::Wavelet | SpatialVariant::LumaChroma => FP16_SPATIAL_TOLERANCE,
            };
            let mut stage = SpatialBenchStage::new(recipe.id, variant, &setup).map_err(|e| e.to_string())?;
            run_frames(request, &probe_config, frames, &mut stage, tolerance, |s, f, r| {
                let applied = matches!(
                    s.denoiser().last_outcome(),
                    SpatialGpuOutcome::Processed(SpatialOutcome::Applied { .. })
                );
                let (cpu, outcome) =
                    run_spatial_frame(variant, r, f, SpatialCountInput::SingleFrame, &SpatialParams::default())
                        .map_err(|e| e.to_string())?;
                Ok((applied && matches!(outcome, SpatialOutcome::Applied { .. }), cpu))
            })
        }
        SpatialBenchKind::Pair(_) => Err("связки помечены CostOnly и паритет не запрашивают".to_owned()),
    }
}

fn run_frames<S: isp_vulkan::saturation::BenchMosaicStage>(
    request: &StageParityRequest<'_>,
    probe_config: &StageParityProbeConfig,
    frames: u32,
    stage: &mut S,
    tolerance: SampleTolerance,
    mut run_cpu: impl FnMut(&S, &denoise_model::NoiseThresholds, &FrameInput<'_>) -> Result<(bool, MosaicPlane), String>,
) -> Result<StageParityRecord, String> {
    let mut probe = StageParityProbe::new(request.context, *probe_config, request.params.clone(), stage.access())
        .map_err(|e| e.to_string())?;
    let plane_ref = PlaneRef::from_meaning(&probe.meaning_facts())?;
    let mut max_abs = 0.0_f32;
    let mut over_tolerance = 0_u64;
    let mut nan_samples = 0_u64;
    let mut applied_frames = 0_u32;
    let mut first_violation = None;
    let mut coverage = ParityCoverage::default();

    for frame_index in 0..u64::from(frames) {
        let StageProbeFrame { facts, input, output } = probe
            .run_frame_blocking(frame_index, stage)
            .map_err(|e| e.to_string())?;
        for (val, clip) in input.iter().zip(&plane_ref.clip_levels) {
            coverage.input_clipped += u64::from(*val >= *clip);
            coverage.input_zero += u64::from(*val == 0.0);
        }
        let noise = noise_thresholds(facts.noise).map_err(|e| e.to_string())?;
        let mosaic = MosaicPlane::new(plane_ref.geometry, input).map_err(|e| e.to_string())?;
        let (ok, expected) = run_cpu(
            stage,
            &noise,
            &FrameInput {
                mosaic: &mosaic,
                gains: &plane_ref.gains,
                clip: &plane_ref.clips,
            },
        )?;
        applied_frames += u32::from(ok);
        for (idx, (&g, &c)) in output.iter().zip(expected.values()).enumerate() {
            if !g.is_finite() || !c.is_finite() {
                nan_samples += 1;
                if first_violation.is_none() {
                    first_violation = Some(format!("кадр {frame_index}, отсчёт {idx}: NaN/Inf ({g:e} / {c:e})"));
                }
            } else {
                let d = (g - c).abs();
                max_abs = max_abs.max(d);
                if !tolerance.admits(g, c) {
                    over_tolerance += 1;
                    if first_violation.is_none() {
                        first_violation = Some(format!("кадр {frame_index}, отсчёт {idx}: GPU {g:e}, CPU {c:e}"));
                    }
                }
            }
        }
    }

    Ok(StageParityRecord {
        tolerance: tolerance.label,
        width: request.frame_size.width,
        height: request.frame_size.height,
        frames,
        folded_frames: applied_frames,
        folds_required: frames,
        max_abs,
        over_tolerance,
        nan_samples,
        decision_mismatches: 0,
        memory: MemoryMismatches::default(),
        first_violation,
        coverage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fp16_tolerance_is_strict_in_shadows_and_tracks_ulp_in_highlights() {
        // В тенях и середине (|cpu| <= 0.5) допуск строже плоских 4e-3.
        assert!(FP16_SPATIAL_TOLERANCE.admits(0.100_8, 0.100));
        assert!(!FP16_SPATIAL_TOLERANCE.admits(0.103_0, 0.100));

        // В светах с усилением (2.25…4.5) укладывается в 2–3 ULP fp16.
        assert!(FP16_SPATIAL_TOLERANCE.admits(2.241_965_5, 2.246_018_4));
        assert!(FP16_SPATIAL_TOLERANCE.admits(4.512_5, 4.500_0));

        // Реальный дефект алгоритма в светах по-прежнему отсекается.
        assert!(!FP16_SPATIAL_TOLERANCE.admits(2.280, 2.246));
        assert!(!FP16_SPATIAL_TOLERANCE.admits(4.550, 4.500));
    }

    #[test]
    fn hot_and_bilateral_tolerances_stay_flat() {
        assert!(HOT_TOLERANCE.admits(3.000_01, 3.000_00));
        assert!(!HOT_TOLERANCE.admits(3.000_05, 3.000_00));
        assert!(BILATERAL_TOLERANCE.admits(3.000_15, 3.000_00));
        assert!(!BILATERAL_TOLERANCE.admits(3.000_30, 3.000_00));
    }
}
