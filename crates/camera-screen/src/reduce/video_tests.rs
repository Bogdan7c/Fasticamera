//! Тесты редьюсера видеорежима (`VIDEO`) и жеста `QuickTake` из `PHOTO` (сессия 10):
//! старт/пауза/резюме/стоп, фото во время записи (`VD9`), блокировки по памяти/USB/камере,
//! откат `60 → 30` на фронтальной камере и Dual-Cam, пресеты выдержки `A3` с правилом `180°`
//! и независимые индикаторы видео-помощников `VA6`.

use std::num::NonZeroU64;

use camera_contract::control::{Control, ExposureTime, Iso, ManualExposureAdjustment};
use camera_contract::ids::LensRole;
use settings_contract::DualCamToggle;
use shell_contract::haptics::HapticPattern;
use video_contract::{
    AssistantOverlayToggle, RecordingSpaceEstimate, RecordingState, SpaceStatus, StorageAvailability,
    StorageDestination, VideoAssistantFlags, VideoColorProfile, VideoFps, VideoResolution, VideoStopReason,
    ViewAssistMode, ZebraThresholdIre,
};

use crate::action::{KeyPhase, ScreenAction};
use crate::effect::{Effect, ScreenCameraIntent, VideoRecordingKind, VideoScreenIntent};
use crate::facts::CameraPresence;
use crate::manual_exposure_facts::{ManualExposureFacts, ManualExposureRanges, ManualExposureSupport};
use crate::modes::CaptureMode;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::shutter::ShutterState;
use crate::state::PanelState;
use crate::test_support::{Screen, at_ms, live_facts, settings_facts, zoom_facts};
use crate::video::{CheckedStorage, QuickTakePhase, VideoFacts, shutter_presets_for_fps};

/// Проверка штатного места записи (экран тестов пишет в `DCIM`).
fn dcim_checked(availability: StorageAvailability) -> CheckedStorage {
    CheckedStorage {
        destination: StorageDestination::DefaultMediaStore,
        availability,
    }
}

pub(super) fn ready_storage(is_removable_usb: bool, status: SpaceStatus) -> VideoFacts {
    VideoFacts {
        recording_state: RecordingState::Idle,
        recorded_duration_us: 0,
        storage: Some(dcim_checked(StorageAvailability::Ready {
            free_bytes: 16 * 1024 * 1024 * 1024,
            total_bytes: 64 * 1024 * 1024 * 1024,
            label: if is_removable_usb {
                "USB".into()
            } else {
                "Internal".into()
            },
            is_removable_usb,
        })),
        space_estimate: Some(RecordingSpaceEstimate {
            free_bytes: 16 * 1024 * 1024 * 1024,
            reserve_bytes: 1024 * 1024 * 1024,
            total_bitrate_bps: 50_000_000,
            remaining_seconds: 2400,
            status,
        }),
        video_still_in_flight: false,
        assistant_overlays: VideoAssistantFlags::default(),
        active_torch: None,
        ..VideoFacts::default()
    }
}

pub(super) fn shutter_ns(ns: u64) -> ExposureTime {
    ExposureTime::from_nonzero_nanos(NonZeroU64::new(ns).expect("ненулевая выдержка"))
}

fn iso(value: u32) -> Iso {
    Iso::new(value).expect("ненулевой ISO")
}

fn manual_facts(shutter_ctrl: Control<ExposureTime>) -> ManualExposureFacts {
    ManualExposureFacts {
        shutter_control: shutter_ctrl,
        iso_control: Control::Auto,
        live_shutter: match shutter_ctrl {
            Control::Manual(v) => Some(v),
            Control::Auto => Some(shutter_ns(8_333_333)),
        },
        live_iso: Some(iso(200)),
        support: ManualExposureSupport::Supported(ManualExposureRanges {
            min_shutter: shutter_ns(100_000),
            max_shutter: shutter_ns(1_000_000_000),
            min_iso: iso(100),
            max_iso: iso(6400),
        }),
    }
}

pub(super) fn enter_video(screen: &mut Screen) {
    let t = screen.step(ScreenAction::ModeSelected(CaptureMode::Video));
    assert_eq!(t.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.mode(), CaptureMode::Video);
    screen.step(ScreenAction::VideoFactsChanged(ready_storage(false, SpaceStatus::Ok)));
}

#[test]
fn video_start_pause_resume_stop_lifecycle_and_facts_sync() {
    let mut screen = Screen::ready();
    enter_video(&mut screen);

    let start = screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert_eq!(start.outcome, ActionOutcome::Applied);
    assert!(matches!(screen.state.shutter, ShutterState::Recording { .. }));
    assert!(start.effects.contains(&Effect::Video(VideoScreenIntent::StartRecording(
        VideoRecordingKind::Standard
    ))));

    let mut recording_facts = ready_storage(false, SpaceStatus::Ok);
    recording_facts.recording_state = RecordingState::Recording;
    screen.step(ScreenAction::VideoFactsChanged(recording_facts));

    let pause = screen.step(ScreenAction::VideoPauseResumeTapped { at: at_ms(3_000) });
    assert_eq!(pause.outcome, ActionOutcome::Applied);
    assert!(matches!(screen.state.shutter, ShutterState::Paused { .. }));
    assert!(
        pause
            .effects
            .contains(&Effect::Video(VideoScreenIntent::PauseRecording))
    );

    let mut paused_facts = ready_storage(false, SpaceStatus::Ok);
    paused_facts.recording_state = RecordingState::Paused;
    screen.step(ScreenAction::VideoFactsChanged(paused_facts));

    let resume = screen.step(ScreenAction::VideoPauseResumeTapped { at: at_ms(5_000) });
    assert_eq!(resume.outcome, ActionOutcome::Applied);
    assert!(matches!(screen.state.shutter, ShutterState::Recording { .. }));
    assert!(
        resume
            .effects
            .contains(&Effect::Video(VideoScreenIntent::ResumeRecording))
    );

    let stop = screen.step(ScreenAction::ShutterTapped { at: at_ms(7_000) });
    assert_eq!(stop.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert!(stop.effects.contains(&Effect::Video(VideoScreenIntent::StopRecording(
        VideoStopReason::UserStopped
    ))));
}

#[test]
fn video_still_capture_works_without_stopping_and_blocks_in_flight_retrigger() {
    let mut screen = Screen::ready();
    enter_video(&mut screen);

    let rejected_idle = screen.step(ScreenAction::VideoStillShutterTapped { at: at_ms(500) });
    assert_eq!(rejected_idle.outcome, ActionOutcome::Rejected(Rejection::NotRecording));

    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    let capture = screen.step(ScreenAction::VideoStillShutterTapped { at: at_ms(1_500) });
    assert_eq!(capture.outcome, ActionOutcome::Applied);
    assert!(
        capture
            .effects
            .contains(&Effect::Video(VideoScreenIntent::CaptureVideoStill))
    );
    assert!(screen.state.shutter.is_video_active());

    let mut busy = ready_storage(false, SpaceStatus::Ok);
    busy.recording_state = RecordingState::Recording;
    busy.video_still_in_flight = true;
    screen.step(ScreenAction::VideoFactsChanged(busy));

    let rejected_busy = screen.step(ScreenAction::VideoStillShutterTapped { at: at_ms(1_600) });
    assert_eq!(rejected_busy.outcome, ActionOutcome::Rejected(Rejection::ShutterBusy));
}

#[test]
fn recording_blocks_mode_switch_and_format_popover_changes() {
    let mut screen = Screen::ready();
    enter_video(&mut screen);
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });

    let mode = screen.step(ScreenAction::ModeSelected(CaptureMode::Photo));
    assert_eq!(mode.outcome, ActionOutcome::Rejected(Rejection::RecordingInProgress));
    assert_eq!(screen.state.mode(), CaptureMode::Video);

    let pill = screen.step(ScreenAction::VideoFormatPillTapped);
    assert_eq!(pill.outcome, ActionOutcome::Rejected(Rejection::RecordingInProgress));

    let fps = screen.step(ScreenAction::VideoFpsSelected(VideoFps::Fps30));
    assert_eq!(fps.outcome, ActionOutcome::Rejected(Rejection::RecordingInProgress));
}

#[test]
fn storage_unavailable_usb_off_and_below_hard_stop_reject_recording_start() {
    let mut screen = Screen::ready();
    enter_video(&mut screen);

    let mut usb_off = ready_storage(true, SpaceStatus::Ok);
    usb_off.storage = Some(dcim_checked(StorageAvailability::ExternalStorageUnavailable {
        reason: "USB disconnected".into(),
    }));
    screen.step(ScreenAction::VideoFactsChanged(usb_off));
    let usb_attempt = screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert_eq!(
        usb_attempt.outcome,
        ActionOutcome::Rejected(Rejection::StorageUnavailable)
    );
    assert_eq!(screen.state.shutter, ShutterState::Idle);

    let below_hard_stop = ready_storage(false, SpaceStatus::BelowHardStop);
    screen.step(ScreenAction::VideoFactsChanged(below_hard_stop));
    let hard_stop_attempt = screen.step(ScreenAction::ShutterTapped { at: at_ms(1_100) });
    assert_eq!(
        hard_stop_attempt.outcome,
        ActionOutcome::Rejected(Rejection::StorageUnavailable)
    );
}

#[test]
fn losing_live_camera_aborts_active_recording_with_error_haptic() {
    let mut screen = Screen::ready();
    enter_video(&mut screen);
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert!(screen.state.shutter.is_video_active());

    let mut lost = live_facts();
    lost.presence = CameraPresence::Starting;
    let out = screen.step(ScreenAction::CameraFactsChanged(lost));
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::Video(VideoScreenIntent::StopRecording(
            VideoStopReason::CameraStreamError { .. }
        ))
    )));
    assert!(out.effects.contains(&Effect::Haptic(HapticPattern::Error)));
}

#[test]
fn quicktake_hold_release_stops_and_slide_right_locks_with_rigid_impact() {
    let mut screen = Screen::ready();
    assert_eq!(screen.state.mode(), CaptureMode::Photo);
    screen.step(ScreenAction::VideoFactsChanged(ready_storage(false, SpaceStatus::Ok)));

    // 1) Удержание без замка: отпускание останавливает запись.
    let began = screen.step(ScreenAction::QuickTakeBegan { at: at_ms(1_000) });
    assert_eq!(began.outcome, ActionOutcome::Applied);
    assert!(matches!(
        screen.state.video.quicktake(),
        QuickTakePhase::HoldingTouch { .. }
    ));
    assert!(began.effects.contains(&Effect::Video(VideoScreenIntent::StartRecording(
        VideoRecordingKind::QuickTake
    ))));

    let ended = screen.step(ScreenAction::QuickTakeEnded { at: at_ms(2_000) });
    assert_eq!(ended.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert_eq!(screen.state.video.quicktake(), QuickTakePhase::Inactive);
    assert!(ended.effects.contains(&Effect::Video(VideoScreenIntent::StopRecording(
        VideoStopReason::UserStopped
    ))));

    // 2) Сдвиг вправо >= 72% фиксирует запись и даёт RigidImpact; отпускание пальца запись не гасит.
    screen.step(ScreenAction::QuickTakeBegan { at: at_ms(3_000) });
    let lock_dx = screen.config.widgets.video.quicktake_track_length_pt
        * screen.config.widgets.video.quicktake_lock_threshold_fraction
        + 1.0;
    let locked = screen.step(ScreenAction::QuickTakeDragged {
        delta_x_pt: lock_dx,
        at: at_ms(3_200),
    });
    assert_eq!(locked.outcome, ActionOutcome::Applied);
    assert!(matches!(screen.state.video.quicktake(), QuickTakePhase::Locked { .. }));
    assert!(matches!(screen.state.shutter, ShutterState::RecordingLocked { .. }));
    assert!(locked.effects.contains(&Effect::Haptic(HapticPattern::RigidImpact)));

    let after_release = screen.step(ScreenAction::QuickTakeEnded { at: at_ms(3_400) });
    assert_eq!(
        after_release.outcome,
        ActionOutcome::NoChange(NoChangeReason::AlreadyInVideoState)
    );
    assert!(screen.state.shutter.is_video_active());

    let stopped = screen.step(ScreenAction::ShutterTapped { at: at_ms(5_000) });
    assert_eq!(stopped.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert_eq!(screen.state.video.quicktake(), QuickTakePhase::Inactive);
}

#[test]
fn volume_key_quicktake_in_photo_and_toggle_in_video_with_open_menu() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::VideoFactsChanged(ready_storage(false, SpaceStatus::Ok)));

    // PHOTO: Repeated запускает QuickTake, Released останавливает.
    let rep = screen.step(ScreenAction::VolumeKey {
        phase: KeyPhase::Repeated,
        at: at_ms(1_000),
    });
    assert_eq!(rep.outcome, ActionOutcome::Applied);
    assert!(matches!(
        screen.state.video.quicktake(),
        QuickTakePhase::HoldingVolumeKey { .. }
    ));
    assert!(rep.effects.contains(&Effect::Video(VideoScreenIntent::StartRecording(
        VideoRecordingKind::QuickTake
    ))));

    let rel = screen.step(ScreenAction::VolumeKey {
        phase: KeyPhase::Released,
        at: at_ms(2_000),
    });
    assert_eq!(rel.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.shutter, ShutterState::Idle);
    assert!(rel.effects.contains(&Effect::Video(VideoScreenIntent::StopRecording(
        VideoStopReason::UserStopped
    ))));

    // VIDEO: Pressed переключает запись даже при открытой шторке ControlsMenu и закрывает её.
    enter_video(&mut screen);
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    assert_eq!(screen.state.panel, PanelState::ControlsMenu);

    let start = screen.step(ScreenAction::VolumeKey {
        phase: KeyPhase::Pressed,
        at: at_ms(3_000),
    });
    assert_eq!(start.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.panel, PanelState::Closed);
    assert!(matches!(screen.state.shutter, ShutterState::Recording { .. }));

    let stop = screen.step(ScreenAction::VolumeKey {
        phase: KeyPhase::Pressed,
        at: at_ms(4_000),
    });
    assert_eq!(stop.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.shutter, ShutterState::Idle);
}

#[test]
fn front_camera_and_dual_cam_clamp_60fps_to_30_and_restore_when_disabled() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::CameraFactsChanged(zoom_facts(LensRole::Wide)));
    screen.step(settings_facts(|s| {
        s.video.resolution = VideoResolution::Uhd4K;
        s.video.fps = VideoFps::Fps60;
    }));
    enter_video(&mut screen);

    assert_eq!(screen.state.effective_video_fps(), VideoFps::Fps60);
    assert_eq!(screen.state.effective_video_summary().fps_clamped_from, None);

    // 1) Фронтальная камера сбрасывает 60 -> 30, но пользовательский выбор 60 в настройках не стирается.
    screen.step(ScreenAction::FlipCameraRequested { at: at_ms(1_000) });
    screen.step(ScreenAction::CameraFactsChanged(zoom_facts(LensRole::Front)));
    assert_eq!(screen.state.effective_video_fps(), VideoFps::Fps30);
    assert_eq!(
        screen.state.effective_video_summary().fps_clamped_from,
        Some(VideoFps::Fps60)
    );

    // Возврат на заднюю камеру возвращает 60 fps.
    screen.step(ScreenAction::FlipCameraRequested { at: at_ms(2_000) });
    screen.step(ScreenAction::CameraFactsChanged(zoom_facts(LensRole::Wide)));
    assert_eq!(screen.state.effective_video_fps(), VideoFps::Fps60);
    assert_eq!(screen.state.effective_video_summary().fps_clamped_from, None);

    // 2) Dual-Cam (4K60 -> 4K30) тоже снижает до 30 и возвращает при выключении.
    screen.step(ScreenAction::DualCamToggled(DualCamToggle::On));
    assert_eq!(screen.state.effective_video_fps(), VideoFps::Fps30);
    assert_eq!(
        screen.state.effective_video_summary().fps_clamped_from,
        Some(VideoFps::Fps60)
    );

    screen.step(ScreenAction::DualCamToggled(DualCamToggle::Off));
    assert_eq!(screen.state.effective_video_fps(), VideoFps::Fps60);
    assert_eq!(screen.state.effective_video_summary().fps_clamped_from, None);
}

#[test]
fn manual_shutter_presets_180_rule_clamp_only_when_exceeding_frame_budget_and_live_edit() {
    let presets_24 = shutter_presets_for_fps(VideoFps::Fps24);
    assert_eq!(presets_24.map(|p| p.label), ["1/24", "1/48", "1/96", "1/250"]);
    assert!(presets_24[1].is_180_degree);
    assert_eq!(
        shutter_presets_for_fps(VideoFps::Fps30).map(|p| p.label),
        ["1/30", "1/60", "1/120", "1/250"]
    );
    assert_eq!(
        shutter_presets_for_fps(VideoFps::Fps50).map(|p| p.label),
        ["1/50", "1/100", "1/200", "1/500"]
    );
    assert_eq!(
        shutter_presets_for_fps(VideoFps::Fps60).map(|p| p.label),
        ["1/60", "1/120", "1/240", "1/500"]
    );

    let mut screen = Screen::ready();
    screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps60));
    enter_video(&mut screen);

    let mut facts = live_facts();
    facts.manual_exposure = manual_facts(Control::Auto);
    screen.step(ScreenAction::CameraFactsChanged(facts.clone()));

    // Выбор пресета 180° (1/120) при 60 fps внутри карточки Выдержка + ISO.
    screen.step(ScreenAction::ManualExposureButtonTapped);
    let preset_180 = shutter_presets_for_fps(VideoFps::Fps60)[1];
    let selected = screen.step(ScreenAction::ManualShutterPresetSelected(preset_180));
    assert_eq!(selected.outcome, ActionOutcome::Applied);
    assert!(screen.state.video.shutter_preset_180_locked);
    assert!(
        selected
            .effects
            .contains(&Effect::Camera(ScreenCameraIntent::AdjustExposure(
                ManualExposureAdjustment::Shutter {
                    value: Control::Manual(preset_180.exposure),
                }
            )))
    );

    // При смене FPS 60 -> 24 пересчитывается выдержка 180° -> 1/48 (после подтверждения факта движком).
    facts.manual_exposure = manual_facts(Control::Manual(preset_180.exposure));
    screen.step(ScreenAction::CameraFactsChanged(facts.clone()));
    screen.step(ScreenAction::VideoFormatPillTapped);
    let to_24 = screen.step(ScreenAction::VideoFpsSelected(VideoFps::Fps24));
    let expected_180_24 = shutter_presets_for_fps(VideoFps::Fps24)[1].exposure;
    assert!(
        to_24
            .effects
            .contains(&Effect::Camera(ScreenCameraIntent::AdjustExposure(
                ManualExposureAdjustment::Shutter {
                    value: Control::Manual(expected_180_24),
                }
            )))
    );

    // Отразим применённую настройку fps=30 и произвольную ручную выдержку 1/30 (> 1/60):
    // правило 180° отключено ручным сдвигом, но при переходе 30 -> 60 выдержка 1/30 зажимается в 1/60!
    screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps30));
    screen.step(ScreenAction::ManualExposureButtonTapped);
    facts.manual_exposure = manual_facts(Control::Manual(shutter_presets_for_fps(VideoFps::Fps30)[0].exposure));
    screen.step(ScreenAction::CameraFactsChanged(facts.clone()));
    screen.step(ScreenAction::ManualShutterDragged(
        shutter_presets_for_fps(VideoFps::Fps30)[0].exposure,
    ));
    assert!(!screen.state.video.shutter_preset_180_locked);

    screen.step(ScreenAction::VideoFormatPillTapped);
    let to_60 = screen.step(ScreenAction::VideoFpsSelected(VideoFps::Fps60));
    let max_budget_60 = shutter_ns(1_000_000_000 / 60);
    assert!(
        to_60
            .effects
            .contains(&Effect::Camera(ScreenCameraIntent::AdjustExposure(
                ManualExposureAdjustment::Shutter {
                    value: Control::Manual(max_budget_60),
                }
            )))
    );

    // А быстрая выдержка 1/250 при 30 -> 60 НЕ пересчитывается и НЕ зажимается.
    screen.step(settings_facts(|s| s.video.fps = VideoFps::Fps30));
    let fast_250 = shutter_presets_for_fps(VideoFps::Fps30)[3].exposure;
    facts.manual_exposure = manual_facts(Control::Manual(fast_250));
    screen.step(ScreenAction::CameraFactsChanged(facts));
    // Человек сам ставит 1/250 шкалой: выдержка, урезанная выше до 1/60, больше не «желаемое» (решение 19.12.2026).
    if screen.state.panel != PanelState::Submenu(crate::tools::ToolId::ManualExposure) {
        screen.step(ScreenAction::ManualExposureButtonTapped);
    }
    screen.step(ScreenAction::ManualShutterDragged(fast_250));
    if screen.state.panel != PanelState::VideoFormatPopover {
        screen.step(ScreenAction::VideoFormatPillTapped);
    }
    let untouched = screen.step(ScreenAction::VideoFpsSelected(VideoFps::Fps60));
    assert!(
        !untouched
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Camera(ScreenCameraIntent::AdjustExposure(_))))
    );

    // Во время активной записи разрешён живой выбор пресета выдержки.
    screen.step(ScreenAction::ShutterTapped { at: at_ms(1_000) });
    assert!(screen.state.shutter.is_video_active());
    screen.step(ScreenAction::ManualExposureButtonTapped);
    let live_preset = shutter_presets_for_fps(VideoFps::Fps60)[2];
    let during_rec = screen.step(ScreenAction::ManualShutterPresetSelected(live_preset));
    assert_eq!(during_rec.outcome, ActionOutcome::Applied);
    assert!(
        during_rec
            .effects
            .contains(&Effect::Camera(ScreenCameraIntent::AdjustExposure(
                ManualExposureAdjustment::Shutter {
                    value: Control::Manual(live_preset.exposure),
                }
            )))
    );
}

#[test]
fn va6_assistant_overlays_are_independent_of_view_assist_and_log() {
    let mut screen = Screen::ready();
    screen.step(settings_facts(|s| {
        s.video.color = VideoColorProfile::Sdr8Rec709;
        s.video.view_assist = ViewAssistMode::FlatLog;
    }));
    enter_video(&mut screen);

    let flags = VideoAssistantFlags {
        manual_focus_overlay: AssistantOverlayToggle::On,
        zebra_ire: Some(ZebraThresholdIre::try_from(90u8).expect("90 IRE")),
        focus_peaking: AssistantOverlayToggle::On,
    };
    let out = screen.step(ScreenAction::VideoAssistantOverlaysChanged(flags));
    assert_eq!(out.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.video.assistant_overlays(), flags);
    assert!(
        out.effects
            .contains(&Effect::Video(VideoScreenIntent::SetAssistantOverlays(flags)))
    );

    // View Assist в SDR отклонён, но VA6 остаётся активным.
    let va_rej = screen.step(ScreenAction::VideoViewAssistToggled);
    assert_eq!(va_rej.outcome, ActionOutcome::Rejected(Rejection::UnsupportedOption));
    assert_eq!(screen.state.video.assistant_overlays(), flags);

    // Смена профиля LOG/ViewAssist не сбрасывает VA6.
    screen.step(settings_facts(|s| {
        s.video.color = VideoColorProfile::LogAcescct;
        s.video.view_assist = ViewAssistMode::Rec709Preview;
    }));
    assert_eq!(screen.state.video.assistant_overlays(), flags);
    assert!(screen.state.effective_video_summary().view_assist_active);
    let dual_on = screen.step(ScreenAction::DualCamToggled(DualCamToggle::On));
    assert_eq!(dual_on.outcome, ActionOutcome::Applied);
    assert_eq!(screen.state.video.assistant_overlays(), flags);
    assert!(screen.state.pip().enabled());
}
