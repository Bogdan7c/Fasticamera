//! Сборка записей `stab_frame` и `stab_grid`: решение стабилизатора по ВЫХОДНОМУ кадру.
//!
//! Из-за look-ahead выходной кадр отстаёт от входного на глубину окна, поэтому ключ записи (`seq`, `sensor_ns`) —
//! ключ выходного кадра, а не кадра, поданного последним. Числа берутся из фактов, которые стабилизатор уже
//! посчитал (`StabilizationFacts`); дорогие (`edge_margin_px`, `grid_shift_max_px`) считаются здесь, по запросу, и
//! только когда слой включён.

use frame_journal::record::{
    StabFrameRecord, StabGridRecord, StabHorizon, StabLookAhead, StabMode, StabOutcome, StabRecordError,
    StabilizationRecord,
};
use isp_vulkan::video::VideoWarpGrid;
use video_stabilization::{FrameHorizonReport, StabilizationDegradedReason, StabilizedFrame};

use super::FrameKey;
use super::labels::{degraded_reason_label, grid_source_label, horizon_behavior_label, horizon_reference_label};
use crate::vulkan_backend::camera::journal::stabilization::StabilizerInstance;

/// Что случилось с выходным кадром: исход и (для деградации) причина.
pub(in crate::vulkan_backend::camera::video_stabilization) enum OutputOutcome {
    Ready,
    Passthrough,
    Degraded(StabilizationDegradedReason),
}

/// Всё, из чего собираются записи выходного кадра.
pub(in crate::vulkan_backend::camera::video_stabilization) struct OutputFacts<'a> {
    pub key: FrameKey,
    pub outcome: &'a OutputOutcome,
    pub frame: &'a StabilizedFrame,
    /// Сетка, которая ушла в шейдер; `None` — сетку не удалось перевести в GPU-вид (полная сетка не пишется).
    pub shader_grid: Option<&'a VideoWarpGrid>,
}

/// Запись `stab_frame`.
pub(super) fn build_frame_record(
    instance: StabilizerInstance,
    mode: StabMode,
    facts: &OutputFacts<'_>,
) -> StabilizationRecord {
    let frame = facts.frame;
    let applied = &frame.facts;
    let (outcome, reason, gap) = match facts.outcome {
        OutputOutcome::Ready => (StabOutcome::Ready, None, None),
        OutputOutcome::Passthrough => (StabOutcome::Passthrough, None, None),
        OutputOutcome::Degraded(why) => {
            let (reason, gap) = degraded_reason_label(why);
            (StabOutcome::Degraded, Some(reason), gap)
        }
    };
    let window = applied.look_ahead;
    StabilizationRecord::StabFrame(StabFrameRecord {
        instance: instance.number(),
        frame_id: frame.frame_id,
        seq: facts.key.seq,
        sensor_ns: facts.key.sensor_ns,
        mode,
        outcome,
        reason,
        gap_from_ns: gap.map(|(from_ns, _)| from_ns),
        gap_to_ns: gap.map(|(_, to_ns)| to_ns),
        correction: applied.correction_rad(),
        auto_zoom: applied.auto_zoom,
        crop_scale: applied.crop_scale,
        clamped: applied.clamped,
        grid_boundary_flag: applied.grid_boundary_flag,
        grid_source: grid_source_label(applied.grid_source),
        edge_margin_px: frame.edge_margin_px(),
        limiter: applied.limiter_offsets_rad,
        look_ahead: StabLookAhead {
            future_frames: u32::try_from(window.future_frames).unwrap_or(u32::MAX),
            future_span_ns: window.future_span_ns,
            past_span_ns: window.past_span_ns,
            half_width_ns: window.half_width_ns,
            narrowing: window.narrowing,
        },
        horizon: horizon_record(&frame.horizon),
        angular_speed_rad_s: frame.local_angular_speed_rad_s,
        grid_shift_max_px: frame.grid_shift_max_px(),
    })
}

/// Удержание горизонта на кадре. Наклон горизонта в файле без опоры (нет вертикали) — `NaN`, в журнале `null`:
/// опоры нет, завал измерить нечем (нуль означал бы «горизонт ровный»).
fn horizon_record(report: &FrameHorizonReport) -> StabHorizon {
    StabHorizon {
        behavior: horizon_behavior_label(report.behavior()),
        reference: horizon_reference_label(report.reference()),
        camera_roll_rad: report.camera_roll_rad(),
        applied_roll_rad: report.applied_roll_rad(),
        leveling_roll_rad: report.leveling_roll_rad(),
        file_tilt_rad: report.file_horizon_tilt_rad().unwrap_or(f64::NAN),
        at_limit: report.is_leveling_at_limit(),
        residual_roll_rad: report.residual_roll_rad(),
    }
}

/// Запись `stab_grid`: узлы РОВНО той сетки, что ушла в шейдер.
pub(super) fn build_grid_record(
    instance: StabilizerInstance,
    facts: &OutputFacts<'_>,
    shader_grid: &VideoWarpGrid,
) -> Result<StabilizationRecord, StabRecordError> {
    let nodes = shader_grid.nodes_valid_uv();
    let uv: Vec<f32> = nodes.iter().flatten().copied().collect();
    Ok(StabilizationRecord::StabGrid(StabGridRecord::new(
        instance.number(),
        facts.frame.frame_id,
        facts.key.seq,
        facts.key.sensor_ns,
        shader_grid.cols(),
        shader_grid.rows(),
        &uv,
    )?))
}

#[cfg(test)]
mod output_tests;
