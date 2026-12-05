//! CPU-эталон слитой цепочки шумодава `HotPixels → Anchored CR5 → {Off | Bilateral 5×5 | ChromaOnlyHalfRes}`
//! (сессия `08b`, решения `DN81`–`DN82`).
//!
//! Объединяет эталоны трёх стадий без дублирования формул и отдаёт готовый выход, обновлённую опорную память,
//! карту накопления в координатах текущего кадра и исходы всех трёх шагов.

use crate::anchored::{
    AlignmentReference, AnchorFrameTracker, AnchorStep, AnchoredError, AnchoredMemory, DN_SCALE,
    reconstruct_anchored_frame_counts, run_anchored_frame,
};
use crate::candidates::NoiseCheckParams;
use crate::driver::FrameInput;
use crate::hot_pixels::reference::HotPixelError;
use crate::hot_pixels::{HotPixelOutcome, HotPixelParams, StaticDefectMap, run_hot_pixel_correction};
use crate::ledger::FrameDecision;
use crate::noise_thresholds::NoiseThresholds;
use crate::params::TemporalParams;
use crate::plane::MosaicPlane;
use crate::spatial::{
    SpatialCountInput, SpatialError, SpatialOutcome, SpatialParams, SpatialVariant, bilateral, chroma_half,
    run_spatial_with_filter,
};

/// Пространственный режим слитого шумодава (`DN81`, живое переключение).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FusedSpatialMode {
    /// Без пространственного фильтра (только `HotPixels + Anchored CR5`).
    Off,
    /// Эталонный двусторонний фильтр 5×5 в пространстве ячеек `(Y, Cr, Cb, Dg)`.
    #[default]
    Bilateral5x5,
    /// Эталонная чистка только цветности `(Cr, Cb)` 5×5 в полуразрешении (`G1`/`G2` нетронуты бит-в-бит).
    ChromaOnlyHalfRes,
    /// Быстрый двусторонний фильтр 3×3 в пространстве ячеек `(Y, Cr, Cb, Dg)` для 60 к/с / 4K60.
    Bilateral3x3,
    /// Быстрая чистка только цветности `(Cr, Cb)` 3×3 в полуразрешении для 60 к/с / 4K60.
    ChromaOnlyHalfRes3x3,
}

impl FusedSpatialMode {
    /// Все поддерживаемые режимы.
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::Bilateral5x5,
        Self::ChromaOnlyHalfRes,
        Self::Bilateral3x3,
        Self::ChromaOnlyHalfRes3x3,
    ];

    /// Соответствующий вариант базового пространственного слоя (`None` при `Off` и быстрых режимах `3×3`).
    pub const fn spatial_variant(self) -> Option<SpatialVariant> {
        match self {
            Self::Off | Self::Bilateral3x3 | Self::ChromaOnlyHalfRes3x3 => None,
            Self::Bilateral5x5 => Some(SpatialVariant::Bilateral),
            Self::ChromaOnlyHalfRes => Some(SpatialVariant::ChromaOnlyHalfRes),
        }
    }
}

/// Выполнить пространственный шаг для [`FusedSpatialMode`] с едиными проверками границ и пропуска.
pub fn run_fused_spatial_frame(
    mode: FusedSpatialMode,
    input: &FrameInput<'_>,
    noise: &NoiseThresholds,
    counts: SpatialCountInput<'_>,
    params: &SpatialParams,
) -> Result<(MosaicPlane, Option<SpatialOutcome>), SpatialError> {
    let filter = match mode {
        FusedSpatialMode::Off => return Ok((input.mosaic.clone(), None)),
        FusedSpatialMode::Bilateral5x5 => bilateral::run_bilateral,
        FusedSpatialMode::ChromaOnlyHalfRes => chroma_half::run_chroma_only_half_res,
        FusedSpatialMode::Bilateral3x3 => bilateral::run_bilateral_3x3,
        FusedSpatialMode::ChromaOnlyHalfRes3x3 => chroma_half::run_chroma_only_half_res_3x3,
    };
    let (out, outcome) = run_spatial_with_filter(input, noise, counts, params, filter)?;
    Ok((out, Some(outcome)))
}

/// Ошибка выполнения слитого CPU-эталона.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FusedReferenceError {
    #[error(transparent)]
    HotPixels(#[from] HotPixelError),
    #[error(transparent)]
    Anchored(#[from] AnchoredError),
    #[error(transparent)]
    Spatial(#[from] SpatialError),
}

/// Итог одного кадра слитой цепочки на CPU.
#[derive(Debug, Clone)]
pub struct FusedReferenceResult {
    /// Итоговая очищенная мозаика кадра.
    pub output: MosaicPlane,
    /// Обновлённая опорная память в координатах якоря.
    pub memory: AnchoredMemory,
    /// Карта накопления в координатах текущего кадра (`R8_UINT`, `W/2 × H/2`).
    pub frame_counts: Vec<u8>,
    /// Шаг якоря (`None` на кадре начала памяти).
    pub anchor_step: Option<AnchorStep>,
    /// Итог коррекции горячих пикселей.
    pub hot_outcome: HotPixelOutcome,
    /// Итог пространственного прохода (`None` при `FusedSpatialMode::Off`).
    pub spatial_outcome: Option<SpatialOutcome>,
}

/// Настройки слитого CPU-эталона.
#[derive(Debug, Clone, Copy)]
pub struct FusedReferenceConfig<'a> {
    pub spatial_mode: FusedSpatialMode,
    pub hot_enabled: bool,
    pub hot_params: &'a HotPixelParams,
    pub static_map: Option<&'a StaticDefectMap>,
    pub temporal_knobs: &'a NoiseCheckParams,
    pub temporal_params: &'a TemporalParams,
    pub spatial_params: &'a SpatialParams,
    pub quantize_f16: bool,
}

/// Выполнить один кадр слитой цепочки `HotPixels → Anchored CR5 → Spatial` на CPU.
pub fn run_fused_reference_frame(
    input: &FrameInput<'_>,
    noise: &NoiseThresholds,
    previous_memory: Option<&AnchoredMemory>,
    tracker: &mut AnchorFrameTracker,
    decision: &FrameDecision,
    reference: AlignmentReference,
    config: &FusedReferenceConfig<'_>,
) -> Result<FusedReferenceResult, FusedReferenceError> {
    let (after_hot, hot_outcome) = if config.hot_enabled {
        run_hot_pixel_correction(input, noise, config.static_map, config.hot_params)?
    } else {
        (
            input.mosaic.clone(),
            HotPixelOutcome::Applied {
                replaced_pixels: 0,
                static_map_used: false,
            },
        )
    };

    let hot_input = FrameInput {
        mosaic: &after_hot,
        gains: input.gains,
        clip: input.clip,
    };
    let temporal = run_anchored_frame(
        &hot_input,
        previous_memory,
        tracker,
        decision,
        reference,
        config.temporal_knobs,
        config.temporal_params,
        config.quantize_f16,
    )?;

    let frame_counts = match (&decision, &temporal.anchor_step) {
        (FrameDecision::Fold(_), Some(step)) => {
            reconstruct_anchored_frame_counts(&hot_input, &temporal.memory, step, config.temporal_params)?
        }
        _ => temporal.memory.counts().to_vec(),
    };

    let (output, spatial_outcome) = if config.spatial_mode == FusedSpatialMode::Off {
        (temporal.output, None)
    } else {
        let cw = temporal.output.geometry().width() / 2;
        let ch = temporal.output.geometry().height() / 2;
        let spatial_input = FrameInput {
            mosaic: &temporal.output,
            gains: input.gains,
            clip: input.clip,
        };
        run_fused_spatial_frame(
            config.spatial_mode,
            &spatial_input,
            noise,
            SpatialCountInput::CellByteCounts {
                counts: &frame_counts,
                cell_width: cw,
                cell_height: ch,
            },
            config.spatial_params,
        )?
    };

    let _ = DN_SCALE;
    Ok(FusedReferenceResult {
        output,
        memory: temporal.memory,
        frame_counts,
        anchor_step: temporal.anchor_step,
        hot_outcome,
        spatial_outcome,
    })
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::PixelSize;
    use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance};

    use super::*;
    use crate::anchored::ByteCount;
    use crate::clip::{ClipLevel, SaturationLevel};
    use crate::exposure::ExposureRatio;
    use crate::ledger::{FoldAlignment, FoldPlan, RestartReason};
    use crate::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
    use crate::plane::{BayerLayout, ClipPlane, GainPlane, PlaneGeometry, PlaneOrigin};
    use crate::spatial::cell_transform::{bayer_indices, plane_cell_layout};
    use crate::spatial::params::LumaStrength;

    fn test_noise() -> NoiseThresholds {
        let model = NoiseModel::from_channels(
            [ChannelNoise {
                shot: 1.5e-3,
                read: 6.0e-5,
            }; 4],
        )
        .unwrap();
        NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
            model,
            provenance: NoiseModelProvenance::PhoneProfile,
        })
    }

    fn make_noisy_frame(geom: PlaneGeometry, seed: u64, base: f32) -> MosaicPlane {
        let mut rng = seed;
        let mut samples = vec![0.0_f32; geom.sample_count()];
        for y in 0..geom.height() {
            for x in 0..geom.width() {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let u = ((rng >> 11) as f32) / ((1u64 << 53) as f32) - 0.5;
                samples[geom.index(x, y)] = base + u * 0.02;
            }
        }
        // Одиночный горячий пиксель.
        samples[geom.index(6, 6)] = 0.85;
        MosaicPlane::new(geom, samples).unwrap()
    }

    #[test]
    fn fused_reference_removes_hot_pixel_folds_temporal_and_respects_spatial_mode() {
        let geom = PlaneGeometry::new(
            PixelSize::new(24, 24),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Bggr,
        )
        .unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        let noise = test_noise();

        let m0 = make_noisy_frame(geom, 0x1111_2222_3333_4444, 0.15);
        let m1 = make_noisy_frame(geom, 0x5555_6666_7777_8888, 0.15);

        let hot_params = HotPixelParams::default();
        let temporal_knobs = NoiseCheckParams::default();
        let temporal_params = TemporalParams {
            limit: AccumulationLimit::new(16.0).unwrap(),
            sampler: HistorySampler::CatmullRom,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let spatial_params = SpatialParams::default();
        let fold = FrameDecision::Fold(FoldPlan {
            exposure_ratio: ExposureRatio::UNITY,
            alignment: FoldAlignment::AssumedStatic,
            noise: match noise {
                NoiseThresholds::Ready(n) => n,
                _ => unreachable!(),
            },
            skipped_frames: 0,
        });

        let mut tracker = AnchorFrameTracker::new();
        let cfg_off = FusedReferenceConfig {
            spatial_mode: FusedSpatialMode::Off,
            hot_enabled: true,
            hot_params: &hot_params,
            static_map: None,
            temporal_knobs: &temporal_knobs,
            temporal_params: &temporal_params,
            spatial_params: &spatial_params,
            quantize_f16: true,
        };
        let res0 = run_fused_reference_frame(
            &FrameInput {
                mosaic: &m0,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            None,
            &mut tracker,
            &FrameDecision::Restart(RestartReason::FirstFrame),
            AlignmentReference::PreviousFrame,
            &cfg_off,
        )
        .unwrap();
        assert!(res0.output.value(6, 6) < 0.25, "горячий пиксель должен быть убран");
        assert!(res0.spatial_outcome.is_none());

        // Прогоняем 2-й кадр в трёх пространственных режимах от той же памяти.
        let mut t_off = tracker.clone();
        let r_off = run_fused_reference_frame(
            &FrameInput {
                mosaic: &m1,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            Some(&res0.memory),
            &mut t_off,
            &fold,
            AlignmentReference::PreviousFrame,
            &cfg_off,
        )
        .unwrap();
        assert!(r_off.frame_counts.iter().all(|&b| ByteCount::decode(b).frames > 1.0));

        let mut t_bil = tracker.clone();
        let cfg_bil = FusedReferenceConfig {
            spatial_mode: FusedSpatialMode::Bilateral5x5,
            ..cfg_off
        };
        let r_bil = run_fused_reference_frame(
            &FrameInput {
                mosaic: &m1,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            Some(&res0.memory),
            &mut t_bil,
            &fold,
            AlignmentReference::PreviousFrame,
            &cfg_bil,
        )
        .unwrap();
        assert!(matches!(r_bil.spatial_outcome, Some(SpatialOutcome::Applied { .. })));

        let mut t_chalf = tracker.clone();
        let cfg_chalf = FusedReferenceConfig {
            spatial_mode: FusedSpatialMode::ChromaOnlyHalfRes,
            ..cfg_off
        };
        let r_chalf = run_fused_reference_frame(
            &FrameInput {
                mosaic: &m1,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            Some(&res0.memory),
            &mut t_chalf,
            &fold,
            AlignmentReference::PreviousFrame,
            &cfg_chalf,
        )
        .unwrap();

        // На n_eff = 2.0 (после 1 сложения) Smart Chroma подмешивает очистку Y (fresh_luma_mix = 0.5),
        // снижая яркостный шум относительно Off; при n_eff >= 3.0 зелёные G1/G2 остаются бит-в-бит.
        let std_luma = |plane: &MosaicPlane| -> f32 {
            let mean = plane.values().iter().sum::<f32>() / plane.values().len() as f32;
            (plane.values().iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / plane.values().len() as f32).sqrt()
        };
        assert!(std_luma(&r_chalf.output) <= std_luma(&r_off.output));
        assert!(std_luma(&r_bil.output) < std_luma(&r_off.output));

        // Добираем до n_eff >= 3.0 ещё двумя статическими кадрами и сверяем бит-в-бит сохранность G1/G2.
        let mut r_off_4 = r_off;
        let mut r_chalf_4 = r_chalf;
        for _ in 0..2 {
            r_off_4 = run_fused_reference_frame(
                &FrameInput {
                    mosaic: &m1,
                    gains: &gains,
                    clip: &clip,
                },
                &noise,
                Some(&r_off_4.memory),
                &mut t_off,
                &fold,
                AlignmentReference::PreviousFrame,
                &cfg_off,
            )
            .unwrap();
            r_chalf_4 = run_fused_reference_frame(
                &FrameInput {
                    mosaic: &m1,
                    gains: &gains,
                    clip: &clip,
                },
                &noise,
                Some(&r_chalf_4.memory),
                &mut t_chalf,
                &fold,
                AlignmentReference::PreviousFrame,
                &cfg_chalf,
            )
            .unwrap();
        }
        let layout = plane_cell_layout(&geom);
        let [_ir, ig1, ig2, _ib] = bayer_indices(layout);
        let offsets = [(0u32, 0u32), (1, 0), (0, 1), (1, 1)];
        for cy in 0..geom.height() / 2 {
            for cx in 0..geom.width() / 2 {
                for g_idx in [ig1, ig2] {
                    let (ox, oy) = offsets[g_idx];
                    let x = cx * 2 + ox;
                    let y = cy * 2 + oy;
                    assert_eq!(
                        r_chalf_4.output.value(x, y).to_bits(),
                        r_off_4.output.value(x, y).to_bits(),
                        "G1/G2 в ChromaOnlyHalfRes при n_eff >= 3.0 должны совпадать с временным слоем бит-в-бит"
                    );
                }
            }
        }
        let _ = LumaStrength::new(0.5);
    }

    #[test]
    fn fused_reference_preserves_negative_below_black_mean() {
        let geom = PlaneGeometry::new(
            PixelSize::new(16, 16),
            PlaneOrigin { left: 0, top: 0 },
            BayerLayout::Rggb,
        )
        .unwrap();
        let gains = GainPlane::unity(geom);
        let clip = ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
        let noise = test_noise();

        let make_dark = |sign_flip: f32| {
            let mut vals = vec![0.0_f32; geom.sample_count()];
            for y in 0..16 {
                for x in 0..16 {
                    let s = if ((x / 2 + y / 2) & 1) == 0 { 0.004 } else { -0.004 };
                    vals[geom.index(x, y)] = s * sign_flip - 0.001;
                }
            }
            MosaicPlane::new(geom, vals).unwrap()
        };

        let d0 = make_dark(1.0);
        let d1 = make_dark(-1.0);
        let mut tracker = AnchorFrameTracker::new();
        let hot_params = HotPixelParams::default();
        let temporal_knobs = NoiseCheckParams::default();
        let temporal_params = TemporalParams {
            limit: AccumulationLimit::new(16.0).unwrap(),
            sampler: HistorySampler::CatmullRom,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let spatial_params = SpatialParams::default();
        let cfg = FusedReferenceConfig {
            spatial_mode: FusedSpatialMode::Bilateral5x5,
            hot_enabled: true,
            hot_params: &hot_params,
            static_map: None,
            temporal_knobs: &temporal_knobs,
            temporal_params: &temporal_params,
            spatial_params: &spatial_params,
            quantize_f16: true,
        };
        let r0 = run_fused_reference_frame(
            &FrameInput {
                mosaic: &d0,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            None,
            &mut tracker,
            &FrameDecision::Restart(RestartReason::FirstFrame),
            AlignmentReference::PreviousFrame,
            &cfg,
        )
        .unwrap();
        let fold = FrameDecision::Fold(FoldPlan {
            exposure_ratio: ExposureRatio::UNITY,
            alignment: FoldAlignment::AssumedStatic,
            noise: match noise {
                NoiseThresholds::Ready(n) => n,
                _ => unreachable!(),
            },
            skipped_frames: 0,
        });
        let r1 = run_fused_reference_frame(
            &FrameInput {
                mosaic: &d1,
                gains: &gains,
                clip: &clip,
            },
            &noise,
            Some(&r0.memory),
            &mut tracker,
            &fold,
            AlignmentReference::PreviousFrame,
            &cfg,
        )
        .unwrap();
        let mean = r1.output.values().iter().sum::<f32>() / r1.output.values().len() as f32;
        assert!((mean + 0.001).abs() < 6e-4, "mean={mean}");
        assert!(r1.output.values().iter().any(|&v| v < 0.0));
    }
}
