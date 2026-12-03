//! Пошаговый паритет слитого шумодава (`FusedDenoiser` vs `denoise_model::run_fused_reference_frame`)
//! на том же устройстве GPU (`STAGE_PROBE_FRAME_SLOTS`, проверка выхода, опорной памяти, счёта и NaN).

use denoise_model::anchored::{
    AlignmentReference, AnchorFrameTracker, AnchoredMemory, ByteCount, CellGrid, reconstruct_anchored_frame_counts,
    reconstruct_anchored_output,
};
use denoise_model::hot_pixels::{HotPixelParams, run_hot_pixel_correction};
use denoise_model::spatial::{SpatialCountInput, SpatialParams};
use denoise_model::{
    ClipLevel, ClipPlane, FrameDecision, FrameFacts, FrameInput, FusedSpatialMode, HistorySampler, MemoryLedger,
    MemoryResetCause, MosaicPlane, NoiseCheckParams, SensorSaturation, run_fused_spatial_frame,
};
use denoise_vulkan::FusedOutcome;
use gpu_vulkan::kit_test_support::read_storage_image_rgba;
use isp_vulkan::quality::MosaicStage;
use isp_vulkan::saturation::{
    BenchMosaicStage, STAGE_PROBE_FRAME_SLOTS, StageParityProbe, StageParityProbeConfig, StageProbeFrame,
};

use super::FusedBenchRecipe;
use super::adapter::{FusedBenchStage, bench_temporal_params};
use crate::saturation_bench::bench_stage::BenchStageSetup;
use crate::saturation_bench::stage_parity::{
    MemoryMismatches, ParityCoverage, StageParityOutcome, StageParityRecord, StageParityRequest,
};
use crate::saturation_bench::temporal_stage::anchored_parity::{
    ANCHORED_MEM_DN_TOL, within_anchored_count_tolerance, within_anchored_output_tolerance,
};
use crate::saturation_bench::temporal_stage::device_parity::{ReferencePlane, count_input_coverage};
use crate::saturation_bench::temporal_stage::facts::temporal_facts;

/// Описание допуска для строки паритета (как у опорной памяти: выход `0.008 + 5e-3·|cpu|`, память `≤ 8.0 DN`).
const FUSED_TOLERANCE_TEXT: &str = "fused TMU 8-bit: out ≤ 0.008+5e-3|cpu|; mem ≤ 8.0 DN";
const F16_MIN_NORMAL: f32 = 6.103_515_6e-5;

/// Запускает пошаговую сверку слитого шумодава на GPU против CPU-эталона [`denoise_model::run_fused_reference_frame`].
pub fn measure(recipe: &FusedBenchRecipe, request: &StageParityRequest<'_>) -> StageParityOutcome {
    match run(recipe, request) {
        Ok(record) => StageParityOutcome::Measured(record),
        Err(reason) => StageParityOutcome::Unavailable { reason },
    }
}

fn same_decision_kind(outcome: &FusedOutcome, decision: &FrameDecision) -> bool {
    matches!(
        (outcome, decision),
        (FusedOutcome::Restarted { .. }, FrameDecision::Restart(_))
            | (FusedOutcome::Folded { .. }, FrameDecision::Fold(_))
    )
}

/// При 8-битной интерполяции TMU необрезанный пиксель у самой границы `clip_level`
/// (например `0.9999` на GPU vs `1.00002` на CPU после CR5) может оказаться по разные стороны ветки
/// `orig >= clip_level` в пространственном проходе; вне окрестности `clip_level` допуск не ослабляется.
fn is_near_clip_cliff(temporal_val: f32, clip_level: f32) -> bool {
    (temporal_val - clip_level).abs() <= 0.008 + 0.005 * clip_level.abs()
}

struct ReconstructedFrame {
    expected_output: MosaicPlane,
    temporal_out: Option<MosaicPlane>,
    frame_counts: Option<Vec<u8>>,
    spatial_mode: FusedSpatialMode,
}

struct ClipCliffContext<'a> {
    frame_index: u64,
    frame_input: &'a FrameInput<'a>,
    plane: &'a ReferencePlane,
    noise: &'a denoise_model::NoiseThresholds,
    spatial_params: &'a SpatialParams,
    sampler: HistorySampler,
}

/// Паритет одного отсчёта с проверкой пограничного ветвления `orig >= clip_level` только около `clip_level`.
fn admits_clip_cliff_branch(
    ctx: &ClipCliffContext<'_>,
    gpu_value: f32,
    index: usize,
    recon: &ReconstructedFrame,
    spatial_unclipped: &mut Option<MosaicPlane>,
) -> Result<bool, String> {
    if recon.spatial_mode == FusedSpatialMode::Off {
        return Ok(false);
    }
    let (Some(temporal_out), Some(counts)) = (recon.temporal_out.as_ref(), recon.frame_counts.as_ref()) else {
        return Ok(false);
    };
    let temp_val = temporal_out.values()[index];
    if !is_near_clip_cliff(temp_val, ctx.plane.clip_levels[index]) {
        return Ok(false);
    }
    if within_anchored_output_tolerance(gpu_value, temp_val, ctx.sampler) {
        // GPU выбрал ветку сохранения обрезанного отсчёта (`orig >= clip_level`).
        return Ok(true);
    }
    if spatial_unclipped.is_none() {
        let cw = ctx.plane.geometry.width() / 2;
        let ch = ctx.plane.geometry.height() / 2;
        let high_clip = ClipLevel::new(1.0e6).map_err(|e| e.to_string())?;
        let unclipped_plane = ClipPlane::uniform(ctx.plane.geometry, high_clip);
        let spatial_input = FrameInput {
            mosaic: temporal_out,
            gains: ctx.frame_input.gains,
            clip: &unclipped_plane,
        };
        let (out, _) = run_fused_spatial_frame(
            recon.spatial_mode,
            &spatial_input,
            ctx.noise,
            SpatialCountInput::CellByteCounts {
                counts,
                cell_width: cw,
                cell_height: ch,
            },
            ctx.spatial_params,
        )
        .map_err(|e| format!("пространственный эталон без клиппинга кадра {}: {e}", ctx.frame_index))?;
        *spatial_unclipped = Some(out);
    }
    Ok(spatial_unclipped
        .as_ref()
        .is_some_and(|out| within_anchored_output_tolerance(gpu_value, out.values()[index], ctx.sampler)))
}

fn run(recipe: &FusedBenchRecipe, request: &StageParityRequest<'_>) -> Result<StageParityRecord, String> {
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
    let temporal_params = bench_temporal_params(recipe.sampler)?;
    let temporal_knobs = NoiseCheckParams::default();
    let hot_params = HotPixelParams::default();
    let spatial_params = SpatialParams::default();

    let mut stage =
        FusedBenchStage::new(recipe.id, recipe.sampler, recipe.spatial_mode, &setup).map_err(|e| e.to_string())?;
    let mut probe = StageParityProbe::new(request.context, probe_config, request.params.clone(), stage.access())
        .map_err(|e| e.to_string())?;
    let plane = ReferencePlane::new(&probe.meaning_facts())?;
    let cw = plane.geometry.width() / 2;
    let ch = plane.geometry.height() / 2;

    stage.reset_for_digest();
    let mut ledger = MemoryLedger::new();
    ledger.request_reset(MemoryResetCause::Explicit);
    let mut tracker = AnchorFrameTracker::new();
    let mut memory: Option<AnchoredMemory> = None;

    let mut max_abs = 0.0_f32;
    let mut over_tolerance = 0_u64;
    let mut nan_samples = 0_u64;
    let mut first_violation: Option<String> = None;
    let mut mem_mismatches = MemoryMismatches::default();
    let mut first_mem_violation: Option<String> = None;
    let (mut folded_frames, mut decision_mismatches) = (0_u32, 0_u32);
    let mut coverage = ParityCoverage::default();

    for frame_index in 0..u64::from(request.frames) {
        let StageProbeFrame { facts, input, output } = probe
            .run_frame_blocking(frame_index, &mut stage)
            .map_err(|e| e.to_string())?;
        let temporal = temporal_facts(&facts).map_err(|e| e.to_string())?;
        let decision = ledger.decide(
            &FrameFacts {
                stream: &temporal.stream,
                sequence: temporal.sequence,
                noise: &temporal.noise,
                alignment: &temporal.alignment,
                exposure: temporal.exposure,
            },
            temporal_params.alignment_tolerance,
        );
        let outcome = stage.denoiser().last_outcome();
        folded_frames += u32::from(matches!(outcome, FusedOutcome::Folded { .. }));
        decision_mismatches += u32::from(!same_decision_kind(outcome, &decision));
        count_input_coverage(&mut coverage, &input, &plane.clip_levels);

        let mosaic = MosaicPlane::new(plane.geometry, input).map_err(|e| e.to_string())?;
        let frame_input = FrameInput {
            mosaic: &mosaic,
            gains: &plane.gains,
            clip: &plane.clips,
        };
        let expected = denoise_model::run_fused_reference_frame(
            &frame_input,
            &temporal.noise,
            memory.as_ref(),
            &mut tracker,
            &decision,
            AlignmentReference::PreviousFrame,
            &denoise_model::FusedReferenceConfig {
                spatial_mode: recipe.spatial_mode,
                hot_enabled: true,
                hot_params: &hot_params,
                static_map: None,
                temporal_knobs: &temporal_knobs,
                temporal_params: &temporal_params,
                spatial_params: &spatial_params,
                quantize_f16: true,
            },
        )
        .map_err(|e| format!("слитый эталон кадра {frame_index}: {e}"))?;

        let view = stage
            .denoiser()
            .latest_anchored_history()
            .ok_or_else(|| format!("опорной памяти нет после кадра {frame_index} (итог {outcome:?})"))?;
        if view.origin_cells != tracker.origin_cells() {
            decision_mismatches += 1;
            if first_mem_violation.is_none() {
                first_mem_violation = Some(format!(
                    "кадр {frame_index}: сдвиг окна якоря GPU {:?} ≠ CPU {:?}",
                    view.origin_cells,
                    tracker.origin_cells()
                ));
            }
        }
        let gpu_mem = read_storage_image_rgba(view.values_dn, view.current_use).map_err(|e| e.to_string())?;
        let gpu_counts = view
            .counts
            .read_bytes_blocking(view.current_use)
            .map_err(|e| e.to_string())?;

        for cell in &gpu_mem {
            for &value in cell {
                coverage.memory_zero += u64::from(value == 0.0);
                coverage.memory_f16_subnormal += u64::from(value != 0.0 && value.abs() < F16_MIN_NORMAL);
            }
        }
        for &byte in &gpu_counts {
            let decoded = ByteCount::decode(byte);
            coverage.memory_saturated += u64::from(decoded.saturation == SensorSaturation::Saturated);
            coverage.memory_accumulated += u64::from(decoded.frames > 1.0);
            coverage.max_count = coverage.max_count.max(decoded.frames.round() as u32);
        }

        for (cell_index, (gpu_cell, cpu_cell)) in gpu_mem.iter().zip(expected.memory.values_dn().cells()).enumerate() {
            for ch in 0..4 {
                let (gv, cv) = (gpu_cell[ch], cpu_cell[ch]);
                if !gv.is_finite() || !cv.is_finite() || (gv - cv).abs() > ANCHORED_MEM_DN_TOL {
                    mem_mismatches.values += 1;
                    if first_mem_violation.is_none() {
                        first_mem_violation = Some(format!(
                            "кадр {frame_index}, память яч.{cell_index}[{ch}]: GPU {gv:.2} DN, CPU {cv:.2} DN"
                        ));
                    }
                }
            }
        }
        for (cell_index, (&gb, &cb)) in gpu_counts.iter().zip(expected.memory.counts()).enumerate() {
            let g_dec = ByteCount::decode(gb);
            let c_dec = ByteCount::decode(cb);
            if !within_anchored_count_tolerance(g_dec.frames, c_dec.frames) {
                mem_mismatches.counts += 1;
                if first_mem_violation.is_none() {
                    first_mem_violation = Some(format!(
                        "кадр {frame_index}, счёт яч.{cell_index}: GPU {:.1}, CPU {:.1}",
                        g_dec.frames, c_dec.frames
                    ));
                }
            }
            if g_dec.saturation != c_dec.saturation {
                mem_mismatches.marks += 1;
                if first_mem_violation.is_none() {
                    first_mem_violation = Some(format!(
                        "кадр {frame_index}, метка яч.{cell_index}: GPU {:?}, CPU {:?}",
                        g_dec.saturation, c_dec.saturation
                    ));
                }
            }
        }

        // 2. Восстанавливаем ожидаемый выход от прочитанной памяти GPU (исключаем пороговый скачок TMU на границе `count <= 1.0`,
        //    саму память только что сверили выше с `memory.counts == 0`).
        let grid = CellGrid::new(cw, ch, gpu_mem)
            .ok_or_else(|| format!("размер прочитанной памяти GPU не совпадает с сеткой {cw}×{ch}"))?;
        let gpu_memory = AnchoredMemory::from_parts(plane.geometry, grid, gpu_counts).map_err(|e| e.to_string())?;
        let recon = match (&decision, expected.anchor_step) {
            (FrameDecision::Fold(plan), Some(step)) => {
                let (after_hot, _) = run_hot_pixel_correction(&frame_input, &temporal.noise, None, &hot_params)
                    .map_err(|e| e.to_string())?;
                let hot_input = FrameInput {
                    mosaic: &after_hot,
                    gains: frame_input.gains,
                    clip: frame_input.clip,
                };
                let temporal_out = reconstruct_anchored_output(&hot_input, &gpu_memory, &step, plan, &temporal_params)
                    .map_err(|e| format!("эталон выхода опорной памяти кадра {frame_index}: {e}"))?;
                if recipe.spatial_mode == FusedSpatialMode::Off {
                    ReconstructedFrame {
                        expected_output: temporal_out,
                        temporal_out: None,
                        frame_counts: None,
                        spatial_mode: FusedSpatialMode::Off,
                    }
                } else {
                    let frame_counts =
                        reconstruct_anchored_frame_counts(&hot_input, &gpu_memory, &step, &temporal_params)
                            .map_err(|e| format!("эталон счёта ячеек кадра {frame_index}: {e}"))?;
                    let spatial_input = FrameInput {
                        mosaic: &temporal_out,
                        gains: frame_input.gains,
                        clip: frame_input.clip,
                    };
                    let (spatial_out, _) = run_fused_spatial_frame(
                        recipe.spatial_mode,
                        &spatial_input,
                        &temporal.noise,
                        SpatialCountInput::CellByteCounts {
                            counts: &frame_counts,
                            cell_width: cw,
                            cell_height: ch,
                        },
                        &spatial_params,
                    )
                    .map_err(|e| format!("пространственный эталон кадра {frame_index}: {e}"))?;
                    ReconstructedFrame {
                        expected_output: spatial_out,
                        temporal_out: Some(temporal_out),
                        frame_counts: Some(frame_counts),
                        spatial_mode: recipe.spatial_mode,
                    }
                }
            }
            _ => ReconstructedFrame {
                expected_output: expected.output,
                temporal_out: None,
                frame_counts: None,
                spatial_mode: FusedSpatialMode::Off,
            },
        };

        let cliff_ctx = ClipCliffContext {
            frame_index,
            frame_input: &frame_input,
            plane: &plane,
            noise: &temporal.noise,
            spatial_params: &spatial_params,
            sampler: temporal_params.sampler,
        };
        let mut spatial_unclipped = None;
        for (index, (&gpu_value, &cpu_value)) in output.iter().zip(recon.expected_output.values()).enumerate() {
            let violation = if !gpu_value.is_finite() || !cpu_value.is_finite() {
                nan_samples += 1;
                true
            } else {
                max_abs = max_abs.max((gpu_value - cpu_value).abs());
                let ok = within_anchored_output_tolerance(gpu_value, cpu_value, temporal_params.sampler)
                    || admits_clip_cliff_branch(&cliff_ctx, gpu_value, index, &recon, &mut spatial_unclipped)?;
                let over = !ok;
                over_tolerance += u64::from(over);
                over
            };
            if violation && first_violation.is_none() {
                first_violation = Some(format!(
                    "кадр {frame_index}, отсчёт {index}: GPU {gpu_value:e}, CPU {cpu_value:e}"
                ));
            }
        }

        memory = Some(gpu_memory);
    }

    Ok(StageParityRecord {
        tolerance: FUSED_TOLERANCE_TEXT,
        width: request.frame_size.width,
        height: request.frame_size.height,
        frames: request.frames,
        folded_frames,
        folds_required: request.frames.saturating_sub(1),
        max_abs,
        over_tolerance,
        nan_samples,
        decision_mismatches,
        memory: mem_mismatches,
        first_violation: first_violation.or(first_mem_violation),
        coverage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_cliff_check_activates_only_in_tmu_band_around_clip_level() {
        assert!(is_near_clip_cliff(1.000_02, 1.0));
        assert!(is_near_clip_cliff(0.992, 1.0));
        assert!(!is_near_clip_cliff(0.95, 1.0));
        assert!(!is_near_clip_cliff(1.02, 1.0));
    }
}
