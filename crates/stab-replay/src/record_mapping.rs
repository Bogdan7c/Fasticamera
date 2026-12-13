//! Результат стабилизатора → слова журнала (те же типы `frame-journal`, что читает повтор).
//!
//! Так выход повтора и запись телефона сравниваются как два значения одного типа, а не как «поля там и поля
//! тут». Соглашения, на которых стоит сравнение (продюсер журнала в render-loop обязан писать так же):
//! * `clamped` — `StabilizationFacts::clamped`, а `grid_boundary_flag` — отдельное поле (признак сетки
//!   `WarpGrid::is_boundary_clamped`), `grid_source` — откуда взята сетка;
//! * `at_limit` — `FrameHorizonReport::is_leveling_at_limit()`;
//! * `file_tilt_rad` без опоры (`None`) — «не число»: в журнале `null`, читается как `NaN`;
//! * `edge_margin_px` и `grid_shift_max_px` — методы `StabilizedFrame`, а не факты;
//! * `reason` и `gap_*` — только у деградировавшего кадра.

use camera_motion::answer::GyroUnavailable;
use frame_journal::record::{
    GravityGate as JournalGravityGate, GyroCoverage as JournalCoverage, StabDegradedReason, StabFrameRecord,
    StabGridSource, StabHorizon, StabHorizonBehavior, StabHorizonReference, StabLookAhead, StabMode, StabOutcome,
    StabPushReport,
};
use video_contract::HorizonBehavior;
use video_stabilization::{
    GravityGate, GridSource, GyroCoverage, HorizonReference, PushReport, StabilizationDegradedReason, StabilizedFrame,
    StabilizerOutput,
};

/// Отчёт о подаче кадра → запись `stab_input.push`.
pub fn push_report_record(report: &PushReport) -> StabPushReport {
    let (coverage, gap_from_ns, gap_to_ns) = match report.coverage {
        GyroCoverage::Ok => (JournalCoverage::Ok, None, None),
        GyroCoverage::NoSamples => (JournalCoverage::NoSamples, None, None),
        GyroCoverage::Gap { from_ns, to_ns } => (JournalCoverage::Gap, Some(from_ns), Some(to_ns)),
        GyroCoverage::NonFinite => (JournalCoverage::NonFinite, None, None),
    };
    let gravity_gate = match report.gravity {
        GravityGate::Used => JournalGravityGate::Used,
        GravityGate::Stale => JournalGravityGate::Stale,
        GravityGate::BadMagnitude => JournalGravityGate::BadMagnitude,
        GravityGate::Absent => JournalGravityGate::Absent,
        GravityGate::NotNeeded => JournalGravityGate::NotNeeded,
    };
    StabPushReport {
        coverage,
        gap_from_ns,
        gap_to_ns,
        window_from_ns: report.window_from_ns,
        window_to_ns: report.window_to_ns,
        samples: report.gyro_window.samples,
        first_ns: report.gyro_window.first_ns,
        last_ns: report.gyro_window.last_ns,
        max_spacing_ns: report.gyro_window.max_spacing_ns,
        step_rotation: report.step_rotation_rad(),
        step_dt_ns: report.step_dt_ns,
        gravity_gate,
        gravity_age_ns: report.gravity_age_ns,
    }
}

fn horizon_behavior_word(behavior: HorizonBehavior) -> StabHorizonBehavior {
    match behavior {
        HorizonBehavior::Disabled => StabHorizonBehavior::Disabled,
        HorizonBehavior::Leveling => StabHorizonBehavior::Leveling,
        HorizonBehavior::Full360Lock => StabHorizonBehavior::Full360Lock,
    }
}

fn horizon_reference_word(reference: HorizonReference) -> StabHorizonReference {
    match reference {
        HorizonReference::Gravity => StabHorizonReference::Gravity,
        HorizonReference::Unavailable => StabHorizonReference::Unavailable,
    }
}

/// Горизонт кадра → запись `stab_frame.horizon`.
fn horizon_record(frame: &StabilizedFrame) -> StabHorizon {
    let report = &frame.horizon;
    StabHorizon {
        behavior: horizon_behavior_word(report.behavior()),
        reference: horizon_reference_word(report.reference()),
        camera_roll_rad: report.camera_roll_rad(),
        applied_roll_rad: report.applied_roll_rad(),
        leveling_roll_rad: report.leveling_roll_rad(),
        file_tilt_rad: report.file_horizon_tilt_rad().unwrap_or(f64::NAN),
        at_limit: report.is_leveling_at_limit(),
        residual_roll_rad: report.residual_roll_rad(),
    }
}

/// Ключ выходного кадра в журнале: откуда он взялся.
#[derive(Debug, Clone, Copy)]
pub struct FrameKey {
    /// Номер экземпляра.
    pub instance: u32,
    /// Порядковый номер кадра (из `stab_input` того же `frame_id`).
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Режим стабилизации настроек.
    pub mode: StabMode,
}

/// Выходной кадр стабилизатора → запись `stab_frame`; `None` для `Buffering` (кадра нет).
pub fn frame_record(key: FrameKey, output: &StabilizerOutput) -> Option<StabFrameRecord> {
    let (frame, outcome, reason, gap) = match output {
        StabilizerOutput::Buffering { .. } => return None,
        StabilizerOutput::Ready(frame) => (frame, StabOutcome::Ready, None, None),
        StabilizerOutput::Passthrough(frame) => (frame, StabOutcome::Passthrough, None, None),
        StabilizerOutput::Degraded { frame, reason } => {
            let StabilizationDegradedReason::GyroUnavailable(unavailable) = reason;
            let (word, gap) = match unavailable {
                GyroUnavailable::NoSamples => (StabDegradedReason::NoSamples, None),
                GyroUnavailable::Gap {
                    missing_from,
                    missing_to,
                } => (
                    StabDegradedReason::Gap,
                    Some((missing_from.as_nanos(), missing_to.as_nanos())),
                ),
                GyroUnavailable::NonFiniteInterval => (StabDegradedReason::NonFinite, None),
            };
            (frame, StabOutcome::Degraded, Some(word), gap)
        }
    };
    let facts = &frame.facts;
    let window = &facts.look_ahead;
    Some(StabFrameRecord {
        instance: key.instance,
        frame_id: frame.frame_id,
        seq: key.seq,
        sensor_ns: key.sensor_ns,
        mode: key.mode,
        outcome,
        reason,
        gap_from_ns: gap.map(|(from, _)| from),
        gap_to_ns: gap.map(|(_, to)| to),
        correction: facts.correction_rad(),
        auto_zoom: facts.auto_zoom,
        crop_scale: facts.crop_scale,
        clamped: facts.clamped,
        grid_boundary_flag: facts.grid_boundary_flag,
        grid_source: match facts.grid_source {
            GridSource::Solved => StabGridSource::Solved,
            GridSource::FallbackIdentity => StabGridSource::FallbackIdentity,
            GridSource::Unsolved => StabGridSource::Unsolved,
        },
        edge_margin_px: frame.edge_margin_px(),
        limiter: facts.limiter_offsets_rad,
        look_ahead: StabLookAhead {
            future_frames: u32::try_from(window.future_frames).unwrap_or(u32::MAX),
            future_span_ns: window.future_span_ns,
            past_span_ns: window.past_span_ns,
            half_width_ns: window.half_width_ns,
            narrowing: window.narrowing,
        },
        horizon: horizon_record(frame),
        angular_speed_rad_s: frame.local_angular_speed_rad_s,
        grid_shift_max_px: frame.grid_shift_max_px(),
    })
}

/// Сетка выходного кадра так, как она ушла бы в шейдер: плоский ряд `u0, v0, u1, v1, ...`.
pub fn grid_values(output: &StabilizerOutput) -> Option<Vec<f32>> {
    let frame = output.frame()?;
    Some(frame.warp_grid.sensor_uv().iter().flatten().copied().collect())
}
