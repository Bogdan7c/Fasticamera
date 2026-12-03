//! Пошаговый паритет опорной памяти (`MemoryForm::Anchored`, сессия 05c) на устройстве:
//! раздельно сверяет проход `pack + update` (`memory_anchor` `RGBA16F` в DN 0…1024 и `count_anchor`
//! `R8_UINT`) и проход `output` (восстановление выхода из записанной памяти GPU) с CPU-эталоном
//! `denoise_model::{run_anchored_frame, reconstruct_anchored_output}`.
//!
//! # Зачем сверять `update` и `output` пошагово на их границе
//! Проход `output` имеет порог `count <= 1.0 → оставить сырой кадр`. На ~0,01 % ячеек на границе
//! квантования `1,25` (`ByteCount` `1,0` ↔ `1,5`) разница в 1 ULP или 1/256 TMU переводит один путь
//! в `1,0`, а другой в `1,5`: обе стороны верны в пределах 1 шага счёта, но в `output` берут разные
//! ветки. Раздельная пошаговая сверка (как в `device_parity.rs` между кадрами) сравнивает:
//! 1. `pack + update`: GPU `(memory_anchor, count_anchor)` против CPU `run_anchored_frame` от памяти
//!    GPU предыдущего кадра — ловит любой дефект формулы, ручек, 3×3 окна, шума и упаковки;
//! 2. `output`: GPU `output` против CPU `reconstruct_anchored_output` от только что прочитанной
//!    памяти GPU — проверяет `CR5`/`Bilinear`/`Nearest`, `gain`, флаги обрезки и порог `count <= 1`
//!    на точном допуске (`f32` для `Nearest`, 8-бит TMU для `Bilinear`/`CatmullRom`).

use denoise_model::anchored::{
    AlignmentReference, AnchorFrameTracker, AnchoredMemory, ByteCount, CellGrid, reconstruct_anchored_output,
    run_anchored_frame,
};
use denoise_model::{
    FrameDecision, FrameFacts, FrameInput, HistorySampler, MemoryLedger, MemoryResetCause, MosaicPlane,
    SensorSaturation, TemporalVariant,
};
use denoise_vulkan::TemporalOutcome;
use gpu_vulkan::kit_test_support::read_storage_image_rgba;
use isp_vulkan::quality::MosaicStage;
use isp_vulkan::saturation::{
    BenchMosaicStage, STAGE_PROBE_FRAME_SLOTS, StageParityProbe, StageParityProbeConfig, StageProbeFrame,
};

use super::adapter::DenoiserBenchStage;
use super::device_parity::{CpuReference, ReferencePlane, count_input_coverage, same_decision_kind};
use super::facts::temporal_facts;
use super::memory_parity::within_f32_tolerance;
use super::recipe::TemporalRecipe;
use crate::saturation_bench::bench_stage::BenchStageSetup;
use crate::saturation_bench::stage_parity::{MemoryMismatches, ParityCoverage, StageParityRecord, StageParityRequest};

/// Допуск для отчёта (единицы плоскости и DN).
const ANCHORED_TOLERANCE_TEXT: &str = "Nearest: f32; TMU 8-bit: out ≤ 0.008+5e-3|cpu|; mem ≤ 8.0 DN";
/// Абсолютный допуск выхода при аппаратной TMU-фильтрации (`1/256` на перепаде 1024 DN ≈ 0,004).
const ANCHORED_TMU_OUT_ABS_TOL: f32 = 0.008;
/// Относительный допуск выхода при аппаратной TMU-фильтрации (учитывает `gain` на краю карты).
const ANCHORED_TMU_OUT_REL_TOL: f32 = 0.005;
/// Допуск значения памяти в DN (0…1024): 8-битный шаг TMU (`1024 / 256 = 4,0 DN`) с коэффициентом
/// отрицательных лепестков `CR5` (`× 1,5 = 6,0 DN`) + шаг квантования `f16` (`0,5…1,0 DN` в верхней
/// части диапазона `512…1024 DN`) = `7,0 DN`; берём `8,0 DN` (< 0,8 % полного размаха).
pub(crate) const ANCHORED_MEM_DN_TOL: f32 = 8.0;
/// Порог денормали f16 (2⁻¹⁴).
const F16_MIN_NORMAL: f32 = 6.103_515_6e-5;

/// Допуск по выходу: для `Nearest` — точность `f32`, для TMU (`Bilinear`/`CatmullRom`) — 8-битный TMU.
pub(crate) fn within_anchored_output_tolerance(gpu: f32, cpu: f32, sampler: HistorySampler) -> bool {
    if !gpu.is_finite() || !cpu.is_finite() {
        return false;
    }
    match sampler {
        HistorySampler::Nearest => within_f32_tolerance(gpu, cpu),
        HistorySampler::Bilinear | HistorySampler::CatmullRom => {
            (gpu - cpu).abs() <= ANCHORED_TMU_OUT_ABS_TOL + ANCHORED_TMU_OUT_REL_TOL * cpu.abs()
        }
    }
}

/// Допуск по счёту `ByteCount`: 2 шага квантования (`1,0` кадра) на малом счёте и до 25 % на
/// высоком, где крутизна `1 / (1 − w)` усиливает 8-битный шаг TMU (`1/256`); чужие ручки или
/// сломанная формула дают массовое расхождение в разы по всему кадру.
pub(crate) fn within_anchored_count_tolerance(gpu_frames: f32, cpu_frames: f32) -> bool {
    let tol = 1.0_f32.max(0.25 * cpu_frames);
    (gpu_frames - cpu_frames).abs() <= tol
}

/// Прогон пошагового паритета опорной памяти на устройстве.
pub fn run(
    recipe: &TemporalRecipe,
    reference: &CpuReference,
    request: &StageParityRequest<'_>,
) -> Result<StageParityRecord, String> {
    let TemporalVariant::NoiseModelCheck(knobs) = reference.variant else {
        return Err("опорная память поддерживает только вариант NoiseModelCheck".to_owned());
    };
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
    let mut stage = DenoiserBenchStage::new(&setup, *recipe).map_err(|error| error.to_string())?;
    let mut probe = StageParityProbe::new(request.context, probe_config, request.params.clone(), stage.access())
        .map_err(|error| error.to_string())?;
    let plane = ReferencePlane::new(&probe.meaning_facts())?;
    let cw = plane.geometry.width() / 2;
    let ch = plane.geometry.height() / 2;

    stage.reset_for_digest();
    let mut ledger = MemoryLedger::new();
    ledger.request_reset(MemoryResetCause::Seek);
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
            .map_err(|error| error.to_string())?;
        let temporal = temporal_facts(&facts).map_err(|error| error.to_string())?;
        let decision = ledger.decide(
            &FrameFacts {
                stream: &temporal.stream,
                sequence: temporal.sequence,
                noise: &temporal.noise,
                alignment: &temporal.alignment,
                exposure: temporal.exposure,
            },
            reference.params.alignment_tolerance,
        );
        let outcome = stage.denoiser().last_outcome();
        folded_frames += u32::from(matches!(outcome, TemporalOutcome::Folded { .. }));
        decision_mismatches += u32::from(!same_decision_kind(outcome, &decision));
        count_input_coverage(&mut coverage, &input, &plane.clip_levels);

        let mosaic = MosaicPlane::new(plane.geometry, input).map_err(|error| error.to_string())?;
        let frame_input = FrameInput {
            mosaic: &mosaic,
            gains: &plane.gains,
            clip: &plane.clips,
        };
        let expected = run_anchored_frame(
            &frame_input,
            memory.as_ref(),
            &mut tracker,
            &decision,
            AlignmentReference::PreviousFrame,
            &knobs,
            &reference.params,
            true,
        )
        .map_err(|error| format!("эталон опорной памяти кадра {frame_index}: {error}"))?;

        // 1. Чтение и сверка `memory_anchor` (`RGBA16F` DN) и `count_anchor` (`R8_UINT`) после `pack + update`.
        let view = stage
            .denoiser()
            .latest_anchored_history()
            .ok_or_else(|| format!("опорной памяти слоя нет после кадра {frame_index} (итог {outcome:?})"))?;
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
        let gpu_mem = read_storage_image_rgba(view.values_dn, view.current_use).map_err(|error| error.to_string())?;
        let gpu_counts = view
            .counts
            .read_bytes_blocking(view.current_use)
            .map_err(|error| error.to_string())?;

        // Покрытие памяти.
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

        // Сверка значений памяти (в DN 0…1024).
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
        // Сверка однобайтового счёта и метки насыщения.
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

        // Собираем память GPU этого кадра: она идёт и в сверку `output`, и на вход `update` следующего кадра.
        let grid = CellGrid::new(cw, ch, gpu_mem)
            .ok_or_else(|| format!("размер прочитанной памяти GPU не совпадает с сеткой {cw}×{ch}"))?;
        let gpu_memory =
            AnchoredMemory::from_parts(plane.geometry, grid, gpu_counts).map_err(|error| error.to_string())?;

        // 2. Сверка прохода `output` от прочитанной памяти GPU этого кадра.
        let expected_output = match (&decision, expected.anchor_step) {
            (FrameDecision::Fold(plan), Some(step)) => {
                reconstruct_anchored_output(&frame_input, &gpu_memory, &step, plan, &reference.params)
                    .map_err(|error| format!("эталон выхода опорной памяти кадра {frame_index}: {error}"))?
            }
            _ => expected.output,
        };
        for (index, (&gpu_value, &cpu_value)) in output.iter().zip(expected_output.values()).enumerate() {
            let violation = if !gpu_value.is_finite() || !cpu_value.is_finite() {
                nan_samples += 1;
                true
            } else {
                max_abs = max_abs.max((gpu_value - cpu_value).abs());
                let over = !within_anchored_output_tolerance(gpu_value, cpu_value, reference.params.sampler);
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
        tolerance: ANCHORED_TOLERANCE_TEXT,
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
