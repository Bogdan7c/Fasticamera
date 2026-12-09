//! Редьюсер видеорежима (`VIDEO`): старт/стоп/пауза/фото в видео, верхний поповер формата,
//! `View Assist`, телеметрия рекордера, слоты `VA6` и пересчёт ручной выдержки при смене FPS.

use camera_contract::control::{Control, ManualExposureAdjustment};
use settings_contract::SettingChange;
use shell_contract::clock::MonotonicNanos;
use shell_contract::haptics::HapticPattern;
use video_contract::{
    RecordingState, TorchVideoMode, VideoAssistantFlags, VideoColorProfile, VideoFps, VideoResolution, VideoStopReason,
    ViewAssistMode,
};

use super::Ctx;
use crate::action::KeyPhase;
use crate::effect::{Effect, ScreenCameraIntent, VideoRecordingKind, VideoScreenIntent};
use crate::facts::CameraPresence;
use crate::mode_behaviour::ShutterRole;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::shutter::ShutterState;
use crate::state::{PanelState, ShutterVisibility};
use crate::video::{VideoFacts, adjust_manual_shutter_on_fps_change};

/// Снимок фактов видеоподсистемы и хранилища.
pub(super) fn on_facts_changed(ctx: &mut Ctx<'_>, facts: VideoFacts) -> ActionOutcome {
    let prev_recording_state = ctx.state.video.facts.recording_state.clone();
    ctx.state.video.facts = facts.clone();
    match facts.recording_state {
        RecordingState::Recording => {
            if !ctx.state.shutter.is_video_active() {
                ctx.state.shutter = ShutterState::Recording {
                    since: ctx.state.last_time,
                };
                ctx.state.video.start_local_timer(ctx.state.last_time);
            }
        }
        RecordingState::Paused => {
            if matches!(
                ctx.state.shutter,
                ShutterState::Idle | ShutterState::Recording { .. } | ShutterState::RecordingLocked { .. }
            ) {
                let paused_at = ctx.state.last_time;
                ctx.state.video.pause_local_timer(paused_at);
                ctx.state.shutter = ShutterState::Paused {
                    since: paused_at,
                    elapsed_before_pause_us: ctx.state.video.local_accumulated_us,
                };
            }
        }
        RecordingState::Idle if prev_recording_state != RecordingState::Idle => {
            ctx.state.shutter = ShutterState::Idle;
            ctx.state.video.quicktake = crate::video::QuickTakePhase::Inactive;
            ctx.state.video.reset_local_timer();
        }
        RecordingState::Failed(reason) => {
            if ctx.state.shutter.is_video_active() || prev_recording_state != RecordingState::Failed(reason) {
                ctx.state.shutter = ShutterState::Idle;
                ctx.state.video.quicktake = crate::video::QuickTakePhase::Inactive;
                ctx.state.video.reset_local_timer();
                ctx.emit(Effect::Haptic(HapticPattern::Error));
            }
        }
        RecordingState::Idle | RecordingState::Stopping => {}
    }
    ActionOutcome::Applied
}

/// Тап по кнопке затвора в режиме `VIDEO`: запуск или остановка записи.
pub(super) fn on_shutter_button(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    if ctx.state.shutter_visibility() == ShutterVisibility::HiddenUnderDrawer {
        return ActionOutcome::Rejected(Rejection::ShutterHiddenByMenu);
    }
    toggle_recording(ctx, at)
}

/// Аппаратная клавиша громкости в режиме `VIDEO` (работает и при открытом меню Controls).
pub(super) fn on_volume_key(ctx: &mut Ctx<'_>, phase: KeyPhase, at: MonotonicNanos) -> ActionOutcome {
    match phase {
        KeyPhase::Pressed => toggle_recording(ctx, at),
        KeyPhase::Released | KeyPhase::Repeated => ActionOutcome::NoChange(NoChangeReason::KeyHoldNotSupported),
    }
}

fn toggle_recording(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    if ctx.state.shutter.is_video_active() {
        stop_recording(ctx, VideoStopReason::UserStopped)
    } else if ctx.state.shutter == ShutterState::Idle {
        start_recording(ctx, VideoRecordingKind::Standard, at)
    } else {
        ActionOutcome::Rejected(Rejection::ShutterBusy)
    }
}

/// Общий запуск видеозаписи из `Idle` (режим `VIDEO` или `QuickTake`).
pub(super) fn start_recording(ctx: &mut Ctx<'_>, kind: VideoRecordingKind, at: MonotonicNanos) -> ActionOutcome {
    if ctx.state.facts.presence != CameraPresence::Live {
        return ActionOutcome::Rejected(Rejection::CameraNotLive);
    }
    if matches!(
        ctx.state.video.facts.recording_state,
        RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping
    ) {
        return ActionOutcome::Rejected(Rejection::VideoStillBusy);
    }
    if !ctx.state.effective_video_summary().can_start_recording {
        return ActionOutcome::Rejected(Rejection::StorageUnavailable);
    }
    // Верхний поповер формата и меню Controls несовместимы с активной записью; ручная карточка может остаться открытой.
    if matches!(
        ctx.state.panel,
        PanelState::VideoFormatPopover | PanelState::ControlsMenu
    ) {
        ctx.state.panel = PanelState::Closed;
    }
    ctx.state.shutter = ShutterState::Recording { since: at };
    ctx.state.video.start_local_timer(at);
    ctx.emit(Effect::Video(VideoScreenIntent::StartRecording(kind)));
    ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
    ActionOutcome::Applied
}

/// Общая остановка активной видеозаписи (и QuickTake).
pub(super) fn stop_recording(ctx: &mut Ctx<'_>, reason: VideoStopReason) -> ActionOutcome {
    if !ctx.state.shutter.is_video_active() {
        return ActionOutcome::Rejected(Rejection::NotRecording);
    }
    ctx.state.shutter = ShutterState::Idle;
    ctx.state.video.quicktake = crate::video::QuickTakePhase::Inactive;
    ctx.state.video.reset_local_timer();
    ctx.emit(Effect::Video(VideoScreenIntent::StopRecording(reason)));
    ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
    ActionOutcome::Applied
}

/// Аварийная остановка записи при потере живой камеры.
pub(super) fn abort_on_camera_lost(ctx: &mut Ctx<'_>) {
    if !ctx.state.shutter.is_video_active() {
        return;
    }
    ctx.state.shutter = ShutterState::Idle;
    ctx.state.video.quicktake = crate::video::QuickTakePhase::Inactive;
    ctx.state.video.reset_local_timer();
    ctx.emit(Effect::Video(VideoScreenIntent::StopRecording(
        VideoStopReason::CameraStreamError {
            detail: "потеряна живая камера".to_owned(),
        },
    )));
    ctx.emit(Effect::Haptic(HapticPattern::Error));
}

/// Боковая кнопка `Pause / Resume` слева от затвора во время записи.
pub(super) fn on_pause_resume_tapped(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    match ctx.state.shutter {
        ShutterState::Recording { .. } | ShutterState::RecordingLocked { .. } => {
            ctx.state.video.pause_local_timer(at);
            ctx.state.shutter = ShutterState::Paused {
                since: at,
                elapsed_before_pause_us: ctx.state.video.local_accumulated_us,
            };
            ctx.emit(Effect::Video(VideoScreenIntent::PauseRecording));
            ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
            ActionOutcome::Applied
        }
        ShutterState::Paused { .. } => {
            ctx.state.video.resume_local_timer(at);
            ctx.state.shutter = if matches!(ctx.state.video.quicktake, crate::video::QuickTakePhase::Locked { .. }) {
                ShutterState::RecordingLocked { since: at }
            } else {
                ShutterState::Recording { since: at }
            };
            ctx.emit(Effect::Video(VideoScreenIntent::ResumeRecording));
            ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
            ActionOutcome::Applied
        }
        _ => ActionOutcome::Rejected(Rejection::NotRecording),
    }
}

/// Боковая кнопка `Photo` справа от затвора во время записи (`VD9`: фото без остановки видео).
pub(super) fn on_still_shutter_tapped(ctx: &mut Ctx<'_>, _at: MonotonicNanos) -> ActionOutcome {
    if !ctx.state.shutter.is_video_active() {
        return ActionOutcome::Rejected(Rejection::NotRecording);
    }
    if ctx.state.facts.presence != CameraPresence::Live {
        return ActionOutcome::Rejected(Rejection::CameraNotLive);
    }
    if ctx.state.video.facts.video_still_in_flight {
        return ActionOutcome::Rejected(Rejection::ShutterBusy);
    }
    ctx.emit(Effect::Video(VideoScreenIntent::CaptureVideoStill));
    ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
    ActionOutcome::Applied
}

/// Тап по верхней плашке формата (`4K · 60 · LOG`): открыть или закрыть поповер.
pub(super) fn on_format_pill_tapped(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if ctx.state.mode_behaviour().shutter_role != ShutterRole::Video {
        return ActionOutcome::Rejected(Rejection::NotAvailableInMode);
    }
    if ctx.state.shutter.is_video_active() {
        return ActionOutcome::Rejected(Rejection::RecordingInProgress);
    }
    ctx.state.panel = if ctx.state.panel == PanelState::VideoFormatPopover {
        PanelState::Closed
    } else {
        PanelState::VideoFormatPopover
    };
    ActionOutcome::Applied
}

/// Выбор разрешения в верхнем поповере формата.
pub(super) fn on_resolution_selected(ctx: &mut Ctx<'_>, resolution: VideoResolution) -> ActionOutcome {
    if let Err(rejected) = require_format_popover_idle(ctx) {
        return rejected;
    }
    if ctx.state.settings_view.video().resolution == resolution {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    ctx.emit(Effect::Settings(SettingChange::VideoResolution(resolution)));
    let mut hypothetical = ctx.state.settings_view.video();
    hypothetical.resolution = resolution;
    let (new_fps, _) = crate::video::facts::resolve_effective_fps(&hypothetical, ctx.state.zoom.facing());
    sync_manual_shutter_to_fps(ctx, new_fps);
    ActionOutcome::Applied
}

/// Выбор FPS в верхнем поповере формата (плюс живой пересчёт ручной выдержки по `A3`).
pub(super) fn on_fps_selected(ctx: &mut Ctx<'_>, fps: VideoFps) -> ActionOutcome {
    if let Err(rejected) = require_format_popover_idle(ctx) {
        return rejected;
    }
    if ctx.state.settings_view.video().fps == fps {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    ctx.emit(Effect::Settings(SettingChange::VideoFps(fps)));
    let mut hypothetical = ctx.state.settings_view.video();
    hypothetical.fps = fps;
    let (new_fps, _) = crate::video::facts::resolve_effective_fps(&hypothetical, ctx.state.zoom.facing());
    sync_manual_shutter_to_fps(ctx, new_fps);
    ActionOutcome::Applied
}

/// Выбор цветового профиля в верхнем поповере формата (`SDR / HDR / LOG`).
pub(super) fn on_color_selected(ctx: &mut Ctx<'_>, profile: VideoColorProfile) -> ActionOutcome {
    if let Err(rejected) = require_format_popover_idle(ctx) {
        return rejected;
    }
    if ctx.state.settings_view.video().color == profile {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    ctx.emit(Effect::Settings(SettingChange::VideoColorProfile(profile)));
    ActionOutcome::Applied
}

/// Переключение `View Assist` (`FlatLog ↔ Rec709Preview`) в поповере формата.
pub(super) fn on_view_assist_toggled(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if ctx.state.mode_behaviour().shutter_role != ShutterRole::Video {
        return ActionOutcome::Rejected(Rejection::NotAvailableInMode);
    }
    let video = ctx.state.settings_view.video();
    if video.color != VideoColorProfile::LogAcescct {
        return ActionOutcome::Rejected(Rejection::UnsupportedOption);
    }
    let next = match video.view_assist {
        ViewAssistMode::FlatLog => ViewAssistMode::Rec709Preview,
        ViewAssistMode::Rec709Preview => ViewAssistMode::FlatLog,
    };
    emit_view_assist(ctx, next);
    ActionOutcome::Applied
}

pub(super) fn emit_view_assist(ctx: &mut Ctx<'_>, mode: ViewAssistMode) {
    ctx.emit(Effect::Settings(SettingChange::VideoViewAssist(mode)));
    ctx.emit(Effect::Video(VideoScreenIntent::SetViewAssist(mode)));
}

pub(super) fn cycle_torch(ctx: &mut Ctx<'_>) {
    let next = match ctx.state.settings_view.video().torch {
        TorchVideoMode::Off => TorchVideoMode::On,
        TorchVideoMode::On => TorchVideoMode::Auto,
        TorchVideoMode::Auto => TorchVideoMode::Off,
    };
    ctx.emit(Effect::Settings(SettingChange::VideoTorch(next)));
    ctx.emit(Effect::Video(VideoScreenIntent::SetTorch(next)));
}

/// Обновление флагов видео-помощников (`VA6`: MF / Zebra / Peaking).
pub(super) fn on_assistant_overlays_changed(ctx: &mut Ctx<'_>, flags: VideoAssistantFlags) -> ActionOutcome {
    if ctx.state.video.assistant_overlays == flags {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    ctx.state.video.assistant_overlays = flags;
    ctx.emit(Effect::Video(VideoScreenIntent::SetAssistantOverlays(flags)));
    ActionOutcome::Applied
}

/// Пересчитывает активную ручную выдержку при смене действующего FPS (`A3`), если режим `VIDEO`
/// или идёт видеозапись.
pub(super) fn sync_manual_shutter_to_fps(ctx: &mut Ctx<'_>, new_fps: VideoFps) {
    if ctx.state.mode_behaviour().shutter_role != ShutterRole::Video && !ctx.state.shutter.is_video_active() {
        return;
    }
    if let Some(adjusted) = adjust_manual_shutter_on_fps_change(
        &ctx.state.facts.manual_exposure,
        new_fps,
        ctx.state.video.shutter_preset_180_locked,
    ) {
        ctx.emit(Effect::Camera(ScreenCameraIntent::AdjustExposure(
            ManualExposureAdjustment::Shutter {
                value: Control::Manual(adjusted),
            },
        )));
    }
}

fn require_format_popover_idle(ctx: &Ctx<'_>) -> Result<(), ActionOutcome> {
    if ctx.state.mode_behaviour().shutter_role != ShutterRole::Video {
        return Err(ActionOutcome::Rejected(Rejection::NotAvailableInMode));
    }
    if ctx.state.shutter.is_video_active() {
        return Err(ActionOutcome::Rejected(Rejection::RecordingInProgress));
    }
    if ctx.state.panel != PanelState::VideoFormatPopover {
        return Err(ActionOutcome::Rejected(Rejection::OptionNotInSubmenu));
    }
    Ok(())
}
