//! Перевод доменных типов камеры в словарь журнала (`frame-journal` лист графа и домена не знает).
//!
//! Функции чистые и тотальные: каждый вариант домена переведён явно (`match` без `_`), поэтому новый вариант
//! домена не соберётся, пока его не назовут в журнале.

use camera_contract::auto_exposure::ExposureTrackingPause;
use camera_contract::control::CaptureIntent;
use camera_contract::ids::LensFacing;
use camera_contract::three_a::{AeAfLock, AfState, FlickerProtectionSetting, MainsFrequency};
use camera_contract::zoom::{LensIntent, StandbyDemand, ZoomGesture};
use frame_journal::record::{
    ActionRecord, AdjustedParameter, AdjustmentCause, AeAdjustment, AfStateReading, CameraFacing, CommandRefusal,
    ExposureTrackingPauseRecord, FlickerProtectionMode, FocusFailure, FocusOutcomeKind, LensIntentGesture,
    LensStandbyDemand, LockState, StreamIntent, TransitionKind,
};

use crate::command::InvalidStateReason;
use crate::three_a_status::{AdjustmentReason, ControlAdjustment, ControlParameter, FocusOutcome};
use camera_contract::white::WhiteTransition;

/// Замок AE/AF.
pub(super) fn lock_state(lock: AeAfLock) -> LockState {
    match lock {
        AeAfLock::Unlocked => LockState::Unlocked,
        AeAfLock::Locked => LockState::Locked,
    }
}

/// Для чего поток.
pub(super) fn stream_intent(intent: CaptureIntent) -> StreamIntent {
    match intent {
        CaptureIntent::Preview => StreamIntent::Preview,
        CaptureIntent::VideoRecord => StreamIntent::VideoRecord,
    }
}

/// Защита от мерцания, выбранная человеком.
pub(super) fn flicker_mode(setting: FlickerProtectionSetting) -> FlickerProtectionMode {
    match setting {
        FlickerProtectionSetting::Off => FlickerProtectionMode::Off,
        FlickerProtectionSetting::Protect(MainsFrequency::Hz50) => FlickerProtectionMode::Mains50Hz,
        FlickerProtectionSetting::Protect(MainsFrequency::Hz60) => FlickerProtectionMode::Mains60Hz,
    }
}

/// Намерение объектива в словаре журнала (E43): сторона, увеличение, жест и спрос экрана на тёплые камеры. Спрос — не
/// выбор объектива, но он влияет на движок (кого греть), поэтому входит в намерение.
pub(super) fn lens_intent(intent: LensIntent) -> ActionRecord {
    ActionRecord::LensIntent {
        facing: match intent.facing {
            LensFacing::Back => CameraFacing::Back,
            LensFacing::Front => CameraFacing::Front,
            LensFacing::External => CameraFacing::External,
        },
        ratio: intent.ratio.value(),
        gesture: match intent.gesture {
            ZoomGesture::Discrete => LensIntentGesture::Discrete,
            ZoomGesture::Continuous => LensIntentGesture::Continuous,
        },
        standby: Some(match intent.standby {
            StandbyDemand::KeepNeighbourWarm => LensStandbyDemand::KeepNeighbourWarm,
            StandbyDemand::NotNeeded => LensStandbyDemand::NotNeeded,
        }),
    }
}

/// Пауза слежения автоэкспозиции.
pub(super) fn exposure_pause(pause: ExposureTrackingPause) -> ExposureTrackingPauseRecord {
    match pause {
        ExposureTrackingPause::Running => ExposureTrackingPauseRecord::Running,
        ExposureTrackingPause::Paused => ExposureTrackingPauseRecord::Paused,
    }
}

/// Поправка значения под камеру и поток.
pub(super) fn adjustment(adjustment: &ControlAdjustment) -> AeAdjustment {
    AeAdjustment {
        parameter: match adjustment.parameter {
            ControlParameter::Iso => AdjustedParameter::Iso,
            ControlParameter::Shutter => AdjustedParameter::Shutter,
            ControlParameter::Focus => AdjustedParameter::Focus,
            ControlParameter::ExposureBias => AdjustedParameter::ExposureBias,
            ControlParameter::ExposureTarget => AdjustedParameter::ExposureTarget,
            ControlParameter::WhiteBalanceTemperature | ControlParameter::WhiteBalanceTint => AdjustedParameter::White,
        },
        requested: adjustment.requested,
        applied: adjustment.applied,
        cause: match adjustment.reason {
            AdjustmentReason::BelowCameraRange => AdjustmentCause::BelowCameraRange,
            AdjustmentReason::AboveCameraRange => AdjustmentCause::AboveCameraRange,
            AdjustmentReason::LimitedByFrameDuration => AdjustmentCause::LimitedByFrameDuration,
            AdjustmentReason::LimitedByPreviewShutterCap => AdjustmentCause::LimitedByPreviewShutterCap,
            AdjustmentReason::QuantizedToStep => AdjustmentCause::QuantizedToStep,
            AdjustmentReason::NotSupportedByCamera => AdjustmentCause::NotSupportedByCamera,
            AdjustmentReason::IgnoredWhileExposureFullyManual => AdjustmentCause::IgnoredWhileExposureFullyManual,
            AdjustmentReason::TargetNotReached => AdjustmentCause::TargetNotReached,
            AdjustmentReason::BelowWhiteLimit => AdjustmentCause::BelowWhiteLimit,
            AdjustmentReason::AboveWhiteLimit => AdjustmentCause::AboveWhiteLimit,
        },
    }
}

/// Состояние автофокуса HAL.
pub(super) fn af_state(state: AfState) -> AfStateReading {
    match state {
        AfState::Inactive => AfStateReading::Inactive,
        AfState::PassiveScan => AfStateReading::PassiveScan,
        AfState::PassiveFocused => AfStateReading::PassiveFocused,
        AfState::PassiveUnfocused => AfStateReading::PassiveUnfocused,
        AfState::ActiveScan => AfStateReading::ActiveScan,
        AfState::FocusedLocked => AfStateReading::FocusedLocked,
        AfState::NotFocusedLocked => AfStateReading::NotFocusedLocked,
    }
}

/// Исход фокусировки по тапу.
pub(super) fn focus_outcome(outcome: FocusOutcome) -> FocusOutcomeKind {
    match outcome {
        FocusOutcome::Focused => FocusOutcomeKind::Focused,
        FocusOutcome::NotFocused => FocusOutcomeKind::NotFocused,
        FocusOutcome::TimedOut => FocusOutcomeKind::TimedOut,
        FocusOutcome::TriggerNotDelivered => FocusOutcomeKind::TriggerNotDelivered,
    }
}

/// Исход фокусировки, который считается сбоем; удачный и «не нашёл» сбоем не называются (`None`).
pub(super) fn focus_failure(outcome: FocusOutcome) -> Option<FocusFailure> {
    match outcome {
        FocusOutcome::TimedOut => Some(FocusFailure::TimedOut),
        FocusOutcome::TriggerNotDelivered => Some(FocusFailure::TriggerNotDelivered),
        FocusOutcome::Focused | FocusOutcome::NotFocused => None,
    }
}

/// Отказ команды как «неуместной в этом состоянии».
pub(super) fn command_refusal(reason: InvalidStateReason) -> CommandRefusal {
    match reason {
        InvalidStateReason::NoCameraRequested => CommandRefusal::NoCameraRequested,
        InvalidStateReason::NoStreamModeRequested => CommandRefusal::NoStreamModeRequested,
        InvalidStateReason::EngineFailed => CommandRefusal::EngineFailed,
        InvalidStateReason::NotStreaming => CommandRefusal::NotStreaming,
        InvalidStateReason::BracketInProgress => CommandRefusal::BracketInProgress,
        InvalidStateReason::FlashInProgress => CommandRefusal::FlashInProgress,
        InvalidStateReason::NothingToRestart => CommandRefusal::NothingToRestart,
        InvalidStateReason::RearLensLockedDuringRecording => CommandRefusal::RearLensLockedDuringRecording,
        InvalidStateReason::RestartForbiddenDuringRecording => CommandRefusal::RestartForbiddenDuringRecording,
    }
}

/// Переход к новому белому.
pub(in crate::engine) fn transition(transition: WhiteTransition) -> TransitionKind {
    match transition {
        WhiteTransition::Immediate => TransitionKind::Immediate,
        WhiteTransition::Over(duration) => TransitionKind::Over {
            // Переход измеряется долями секунды: u32 миллисекунд хватает на 49 суток, насыщение — страховка.
            duration_ms: u32::try_from(duration.as_millis()).unwrap_or(u32::MAX),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_refusals_are_journaled_with_their_own_words_and_the_rest_keep_theirs() {
        assert_eq!(
            command_refusal(InvalidStateReason::NothingToRestart),
            CommandRefusal::NothingToRestart
        );
        assert_eq!(
            command_refusal(InvalidStateReason::RestartForbiddenDuringRecording),
            CommandRefusal::RestartForbiddenDuringRecording
        );
        // Чужие причины не слились со словами перезапуска.
        assert_eq!(
            command_refusal(InvalidStateReason::RearLensLockedDuringRecording),
            CommandRefusal::RearLensLockedDuringRecording
        );
        assert_eq!(
            command_refusal(InvalidStateReason::NotStreaming),
            CommandRefusal::NotStreaming
        );
    }
}
