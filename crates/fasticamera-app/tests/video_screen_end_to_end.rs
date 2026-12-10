//! Сквозной хост-тест UI и продуктового пайплайна режима `VIDEO` и `QuickTake` (сессия 10) на продуктовом
//! асинхронном пути (контракт W1): палец / действие → `CameraScreenSource` → `EffectExecutor` →
//! `VideoControlPort` → поток `fasticamera-video-control` → `ProductVideoRecorder` + `SettingsRuntime`.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "в сквозных тестах падение и есть сигнал о провале"
)]

#[allow(dead_code)]
#[path = "video_recording_end_to_end/fakes.rs"]
mod fakes;
#[allow(dead_code)]
#[path = "video_recording_end_to_end/screen_stand.rs"]
mod screen_stand;

use camera_screen::modes::CaptureMode;
use camera_screen::{ScreenAction, ScreenConfig};
use fasticamera::camera_screen_source::{ModeKind, PanelKind, ShutterActivity};
use ui_core::geometry::Point;
use video_contract::{VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode};

use screen_stand::{ScreenStand, StandOptions};

#[test]
fn video_mode_format_popover_recording_still_pause_and_quicktake_end_to_end() {
    let mut stand = ScreenStand::start(StandOptions::default());
    assert_eq!(stand.report().state.mode, ModeKind::Photo);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);

    // 1. PHOTO -> VIDEO и настройка формата через верхний поповер с сохранением в SettingsStore.
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Video));
    assert_eq!(stand.report().state.mode, ModeKind::Video);

    let cfg = &ScreenConfig::default().widgets.video;
    let shift = stand.layout().bottom_anchor_shift_pt();
    let pill_center = cfg.format_pill_touch_rect(shift, 0.0).center();
    stand.tap(pill_center);
    assert_eq!(stand.report().state.panel, PanelKind::VideoFormatPopover);

    stand.send_action(ScreenAction::VideoResolutionSelected(VideoResolution::P1080));
    stand.send_action(ScreenAction::VideoFpsSelected(VideoFps::Fps30));
    stand.send_action(ScreenAction::VideoColorProfileSelected(VideoColorProfile::LogAcescct));
    stand.send_action(ScreenAction::VideoViewAssistToggled);

    let saved_video = stand.store.snapshot().settings.video.clone();
    assert_eq!(saved_video.resolution, VideoResolution::P1080);
    assert_eq!(saved_video.fps, VideoFps::Fps30);
    assert_eq!(saved_video.color, VideoColorProfile::LogAcescct);
    assert_eq!(saved_video.view_assist, ViewAssistMode::Rec709Preview);
    stand.pump_until("ViewAssist применён на рендере", |s| {
        s.platform
            .events()
            .iter()
            .any(|e| e.contains("view_assist:Rec709Preview"))
    });

    // Закрываем поповер и запускаем запись настоящим тапом по затвору.
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Recording);
    stand.pump_until("рекордер подтвердил старт", |s| {
        s.report().state.video_recorder_recording
    });

    // Пауза → Резюме настоящими тапами по левой кнопке.
    let pause_pt = stand.pause_center_pt();
    stand.tap(pause_pt);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Paused);

    stand.tap(pause_pt);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Recording);

    // Неблокирующее фото во время видеозаписи правой кнопкой.
    let photo_pt = stand.photo_center_pt();
    stand.pump_until("рекордер возобновил запись", |s| {
        s.report().state.video_recorder_recording
    });
    stand.tap(photo_pt);
    stand.pump_until(
        "видеофото сохранено в MediaStore без остановки записи",
        |s| s.still_platform.published.lock().unwrap().len() == 1,
    );
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Recording);

    // Остановка видеозаписи тапом по затвору.
    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
    stand.pump_until("первый ролик сохранён", |s| {
        s.journal.snapshot().0.len() == 1
    });

    // 2. Переходим обратно в PHOTO и проверяем QuickTake (удержание + замок вправо + стоп).
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Photo));
    assert_eq!(stand.report().state.mode, ModeKind::Photo);

    let locked_pt = Point::new(shutter.x + cfg.quicktake_track_length_pt, shutter.y);
    stand.hold_and_drag(shutter, locked_pt, 450);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::RecordingLocked);
    stand.pump_until("рекордер подтвердил QuickTake", |s| {
        s.report().state.video_recorder_recording
    });

    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);
    stand.pump_until("ролик QuickTake сохранён", |s| {
        s.journal.snapshot().0.len() == 2
    });

    let events = stand.platform.events();
    let finish_count = events.iter().filter(|e| *e == "encoder:finish").count();
    let fg_stop_count = events.iter().filter(|e| *e == "fg:stop").count();
    assert_eq!(
        finish_count, 2,
        "оба ролика (VIDEO и QuickTake) финализированы: {events:?}"
    );
    assert_eq!(fg_stop_count, 2, "ForegroundService остановлен после обеих записей");
}
