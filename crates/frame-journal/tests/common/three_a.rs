//! Образцы записей слоёв `exposure`, `white`, `focus` для интеграционных тестов (только публичный API crate-а).

use frame_journal::record::{
    AE_ADJUSTMENT_CAPACITY, AdjustedParameter, AdjustmentCause, AeAdjustment, AeArea, AeAuthority, AeConvergence,
    AeFrameRecord, AeMeasurement, AeMeteringRecord, AeMeteringVerdict, AePointReleasedRecord, AeProposalNote,
    AeProposalReviewRecord, AeQuality, AeReach, AeRequestCause, AeRequestExposure, AeRequestLine, AeRequestRecord,
    AeRequestSource, AeSplit, AeStampEcho, AeStampRecord, AeStateReading, AeStats, AeTracking, AfStateReading,
    ExposureFrameRecord, FlickerProtectionMode, FocusFrameRecord, FocusOutcomeKind, FocusPlanRecord,
    FocusProgressRecord, FocusStateCause, FocusStateRecord, HeldWhiteRecord, InlineList, LensStateReading, LockState,
    LowLightShutter, MotionCapState, PointReleaseReason, PointReleaseResult, ProposalVerdict, ResultAnchor,
    ResultOrigin, SceneFlickerReading, SplitAnchorKind, StatsReason, StatsVerdict, StreamIntent, TransitionKind,
    WhiteAppliedFrom, WhiteChromaticityRecord, WhiteFollowMode, WhiteFrameRecord, WhiteHintRecord, WhiteOriginRecord,
    WhitePointRecord, WhiteRamp, WhiteResumeRuleRecord, WhiteReveal, WhiteSourceName, WhiteStateCause,
    WhiteStateRecord,
};

/// Замер сцены с «круглыми» числами, которые `f32` пишет без хвоста.
pub fn measurement() -> AeMeasurement {
    AeMeasurement {
        required_log2_s_iso: -9.5,
        quality: AeQuality::Measured,
        scene_log2_luminance: -3.25,
        clipped_fraction: 0.125,
        dark_fraction: 0.0,
        used_weight: 1.0,
        protection_ev: -0.5,
        mean_luminance: 0.1875,
        mean_green_level: 0.25,
    }
}

/// `ae_frame` кадра `seq`: замер был посчитан по расписанию, предложение опубликовано.
pub fn ae_frame(seq: u64) -> AeFrameRecord {
    AeFrameRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        stats: AeStats {
            period: 3,
            verdict: StatsVerdict::Computed {
                reason: StatsReason::Periodic,
            },
        },
        authority: AeAuthority::Automatic,
        tracking: AeTracking::Running,
        area: AeArea::Point {
            request: 7,
            rect: Some([0.25, 0.5, 0.125, 0.125]),
        },
        lock: LockState::Unlocked,
        bias_ev: -0.5,
        target_log2_s_iso: Some(-9.5),
        convergence: Some(AeConvergence::Searching),
        quality: Some(AeQuality::Measured),
        display_gain_ev: Some(0.25),
        directive_generation: Some(12),
        proposal: Some(AeProposalNote {
            measured_sensor_ns: 1_000 * seq as i64 - 5_000,
            target_log2_s_iso: -9.5,
            convergence: AeConvergence::Searching,
            quality: AeQuality::Measured,
            area: AeArea::WholeFrame,
        }),
    }
}

/// `ae_frame` кадра, на котором статистика не считалась и больше ничего не известно.
pub fn ae_frame_bare(seq: u64) -> AeFrameRecord {
    AeFrameRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        stats: AeStats {
            period: 15,
            verdict: StatsVerdict::SkippedByPeriod,
        },
        authority: AeAuthority::Manual,
        tracking: AeTracking::Paused,
        area: AeArea::WholeFrame,
        lock: LockState::Locked,
        bias_ev: 0.0,
        target_log2_s_iso: None,
        convergence: None,
        quality: None,
        display_gain_ev: None,
        directive_generation: None,
        proposal: None,
    }
}

/// `ae_metering`: принятый замер измеренного кадра `seq`.
pub fn ae_metering(seq: u64) -> AeMeteringRecord {
    AeMeteringRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        area: AeArea::WholeFrame,
        verdict: AeMeteringVerdict::Accepted,
        measurement: Some(measurement()),
    }
}

/// `ae_proposal_review`: предложение принято, цель сдвинулась.
pub fn ae_proposal_review() -> AeProposalReviewRecord {
    AeProposalReviewRecord {
        measured_sensor_ns: 995_000,
        verdict: ProposalVerdict::AcceptedReplanned,
        target_log2_s_iso: Some(-9.5),
        shift_ev: Some(0.75),
    }
}

/// `ae_request` с автоматической экспозицией и одной поправкой.
pub fn ae_request(ticket: u64) -> AeRequestRecord {
    AeRequestRecord {
        ticket,
        cause: AeRequestCause::Submitted,
        line: AeRequestLine::Primary,
        last_result: Some(ResultAnchor {
            frame_number: 41,
            sensor_ns: 990_000,
        }),
        exposure: AeRequestExposure::Sensor {
            exposure_ns: 8_333_333,
            iso: 200,
            source: AeRequestSource::Auto {
                measured_sensor_ns: Some(985_000),
                target_log2_s_iso: Some(-9.25),
            },
        },
        frame_duration_ns: Some(16_666_666),
        stamp: AeStampRecord::FromTarget { compensation_ev: -0.5 },
        split: AeSplit {
            anchor: Some(SplitAnchorKind::Free),
            reach: AeReach::Between {
                darkest_log2_s_iso: -20.0,
                brightest_log2_s_iso: -2.5,
            },
            low_light: Some(LowLightShutter::FastFrameRate),
            motion_cap: Some(MotionCapState::Inactive),
            adjustments: InlineList::from_items(&[AeAdjustment {
                parameter: AdjustedParameter::ExposureTarget,
                requested: 0.0,
                applied: -0.25,
                cause: AdjustmentCause::TargetNotReached,
            }])
            .unwrap(),
        },
        flicker: FlickerProtectionMode::Mains50Hz,
        intent: StreamIntent::VideoRecord,
        stream_generation: Some(3),
    }
}

/// Предельная запись `ae_request`: поправки заполнены до ёмкости.
pub fn ae_request_full_adjustments() -> AeRequestRecord {
    let mut record = ae_request(9);
    let adjustment = AeAdjustment {
        parameter: AdjustedParameter::Iso,
        requested: 12_800.0,
        applied: 6_400.0,
        cause: AdjustmentCause::AboveCameraRange,
    };
    record.split.adjustments = InlineList::from_items(&[adjustment; AE_ADJUSTMENT_CAPACITY]).unwrap();
    record
}

/// `ae_point_released`: точка снята сменой сцены.
pub fn ae_point_released() -> AePointReleasedRecord {
    AePointReleasedRecord {
        request: Some(7),
        cause: PointReleaseReason::SceneChanged,
        outcome: PointReleaseResult::Released,
    }
}

/// `exposure_frame` повторяющегося запроса с вернувшейся меткой.
pub fn exposure_frame(seq: u64) -> ExposureFrameRecord {
    ExposureFrameRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        origin: ResultOrigin::Repeating,
        ticket: Some(5),
        stamp: AeStampEcho::EchoedFromTarget { compensation_ev: 0.25 },
        ae_state: Some(AeStateReading::Converged),
        scene_flicker: Some(SceneFlickerReading::Mains60Hz),
    }
}

/// `white_frame`: применённое белое, идёт переход.
pub fn white_frame(seq: u64) -> WhiteFrameRecord {
    WhiteFrameRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        applied: Some(WhitePointRecord {
            mired: 200.0,
            duv: 0.005,
        }),
        applied_xy: WhiteChromaticityRecord { x: 0.3457, y: 0.3585 },
        applied_from: WhiteAppliedFrom::Directive,
        target: Some(WhitePointRecord { mired: 160.0, duv: 0.0 }),
        transition: WhiteRamp::Ramping { progress: 0.5 },
        directive_generation: Some(4),
        request: Some(2),
        cold_start: Some(WhiteReveal::ShowForced { hidden: 6 }),
    }
}

/// `white_state` белого от телефона со слежением.
pub fn white_state() -> WhiteStateRecord {
    WhiteStateRecord {
        generation: Some(4),
        cause: WhiteStateCause::Followed,
        held: HeldWhiteRecord {
            kelvin: 5000.0,
            duv: 0.0,
            origin: WhiteOriginRecord::Source {
                source: WhiteSourceName::new("phone").unwrap(),
            },
        },
        follow: WhiteFollowMode::Following {
            source: WhiteSourceName::new("phone").unwrap(),
        },
        follow_speed_ms: Some(1500),
        transition: Some(TransitionKind::Over { duration_ms: 300 }),
        request: Some(2),
        resume_rule: WhiteResumeRuleRecord::TakeFromSource,
    }
}

/// `white_hint` с обоими значениями камеры.
pub fn white_hint(seq: u64) -> WhiteHintRecord {
    WhiteHintRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        color_gains: Some([2.0, 1.0, 1.0, 1.5]),
        neutral_point: Some([0.5, 1.0, 0.75]),
    }
}

/// `focus_frame` кадра триггера фокуса.
pub fn focus_frame(seq: u64) -> FocusFrameRecord {
    FocusFrameRecord {
        seq,
        sensor_ns: 1_000 * seq as i64,
        af_state: Some(AfStateReading::ActiveScan),
        lens_state: Some(LensStateReading::Moving),
        focus_distance_diopters: Some(2.5),
        trigger_request: Some(7),
    }
}

/// `focus_state` одной фокусировки по тапу, закончившейся успехом.
pub fn focus_state() -> FocusStateRecord {
    FocusStateRecord {
        cause: FocusStateCause::Changed,
        plan: FocusPlanRecord::SingleShot { request: 7 },
        capture_intent: StreamIntent::Preview,
        progress: FocusProgressRecord::Settled {
            request: 7,
            outcome: FocusOutcomeKind::Focused,
        },
    }
}
