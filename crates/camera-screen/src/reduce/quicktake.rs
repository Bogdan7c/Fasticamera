//! Редьюсер жеста `QuickTake` из режима `PHOTO` (`A4`):
//! удержание затвора (`400 мс`) → запись с красной дорожкой замка → сдвиг вправо (`>= 72%`) фиксирует
//! запись без пальца (`RecordingLocked`); также поддерживается удержание клавиши громкости.

use shell_contract::clock::MonotonicNanos;
use shell_contract::haptics::HapticPattern;
use video_contract::VideoStopReason;

use super::{Ctx, video};
use crate::effect::{Effect, VideoRecordingKind};
use crate::mode_behaviour::ShutterRole;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::shutter::ShutterState;
use crate::state::ShutterVisibility;
use crate::video::QuickTakePhase;

/// Старт удержания затвора на экране в режиме `PHOTO`.
pub(super) fn on_began(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    if ctx.state.mode_behaviour().shutter_role != ShutterRole::Photo {
        return ActionOutcome::Rejected(Rejection::NotAvailableInMode);
    }
    if ctx.state.shutter_visibility() == ShutterVisibility::HiddenUnderDrawer {
        return ActionOutcome::Rejected(Rejection::ShutterHiddenByMenu);
    }
    if ctx.state.shutter != ShutterState::Idle || ctx.state.video.quicktake.is_active() {
        return ActionOutcome::Rejected(Rejection::ShutterBusy);
    }
    let outcome = video::start_recording(ctx, VideoRecordingKind::QuickTake, at);
    if outcome == ActionOutcome::Applied {
        ctx.state.video.quicktake = QuickTakePhase::HoldingTouch {
            started_at: at,
            drag_x_pt: 0.0,
        };
    }
    outcome
}

/// Горизонтальный сдвиг пальца вправо во время удержания QuickTake.
pub(super) fn on_dragged(ctx: &mut Ctx<'_>, delta_x_pt: f64, _at: MonotonicNanos) -> ActionOutcome {
    if !delta_x_pt.is_finite() {
        return ActionOutcome::Rejected(Rejection::UnsupportedOption);
    }
    match ctx.state.video.quicktake {
        QuickTakePhase::HoldingTouch { started_at, drag_x_pt } => {
            let layout = &ctx.config.widgets.video;
            let track_len = layout.quicktake_track_length_pt;
            let threshold = track_len * layout.quicktake_lock_threshold_fraction;
            let clamped = delta_x_pt.clamp(0.0, track_len);
            if clamped >= threshold {
                ctx.state.video.quicktake = QuickTakePhase::Locked { started_at };
                ctx.state.shutter = ShutterState::RecordingLocked { since: started_at };
                ctx.emit(Effect::Haptic(HapticPattern::RigidImpact));
                ActionOutcome::Applied
            } else if (clamped - drag_x_pt).abs() > f64::EPSILON {
                ctx.state.video.quicktake = QuickTakePhase::HoldingTouch {
                    started_at,
                    drag_x_pt: clamped,
                };
                ActionOutcome::Applied
            } else {
                ActionOutcome::NoChange(NoChangeReason::ValueUnchanged)
            }
        }
        QuickTakePhase::Locked { .. } => ActionOutcome::NoChange(NoChangeReason::AlreadyInVideoState),
        QuickTakePhase::Inactive | QuickTakePhase::HoldingVolumeKey { .. } => {
            ActionOutcome::Rejected(Rejection::NotRecording)
        }
    }
}

/// Палец поднят с экрана после удержания QuickTake: без замка запись останавливается, на замке — продолжается.
pub(super) fn on_ended(ctx: &mut Ctx<'_>, _at: MonotonicNanos) -> ActionOutcome {
    match ctx.state.video.quicktake {
        QuickTakePhase::HoldingTouch { .. } => video::stop_recording(ctx, VideoStopReason::UserStopped),
        QuickTakePhase::Locked { .. } => ActionOutcome::NoChange(NoChangeReason::AlreadyInVideoState),
        QuickTakePhase::Inactive | QuickTakePhase::HoldingVolumeKey { .. } => {
            ActionOutcome::Rejected(Rejection::NotRecording)
        }
    }
}

/// Система отменила жест QuickTake: если держали палец, запись останавливается.
pub(super) fn on_cancelled(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if matches!(ctx.state.video.quicktake, QuickTakePhase::HoldingTouch { .. }) {
        video::stop_recording(ctx, VideoStopReason::UserStopped)
    } else {
        ActionOutcome::NoChange(NoChangeReason::NothingToClose)
    }
}

/// Автоповтор клавиши громкости в `PHOTO` запускает QuickTake (пока клавиша не отпущена).
pub(super) fn on_volume_key_repeated(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    match ctx.state.video.quicktake {
        QuickTakePhase::HoldingVolumeKey { .. } => ActionOutcome::NoChange(NoChangeReason::AlreadyInVideoState),
        QuickTakePhase::HoldingTouch { .. } | QuickTakePhase::Locked { .. } => {
            ActionOutcome::NoChange(NoChangeReason::KeyHoldNotSupported)
        }
        QuickTakePhase::Inactive => {
            if ctx.state.shutter != ShutterState::Idle {
                return ActionOutcome::NoChange(NoChangeReason::KeyHoldNotSupported);
            }
            let outcome = video::start_recording(ctx, VideoRecordingKind::QuickTake, at);
            if outcome == ActionOutcome::Applied {
                ctx.state.video.quicktake = QuickTakePhase::HoldingVolumeKey { started_at: at };
            }
            outcome
        }
    }
}

/// Отпускание клавиши громкости в `PHOTO` завершает QuickTake, начатый удержанием этой клавиши.
pub(super) fn on_volume_key_released(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if matches!(ctx.state.video.quicktake, QuickTakePhase::HoldingVolumeKey { .. }) {
        video::stop_recording(ctx, VideoStopReason::UserStopped)
    } else {
        ActionOutcome::NoChange(NoChangeReason::KeyHoldNotSupported)
    }
}
