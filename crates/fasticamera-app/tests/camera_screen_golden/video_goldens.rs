//! Seven GPU golden-тестов режима `VIDEO` (сессия 10): настоящие касания/действия →
//! `CameraScreen` → `DrawList` → `UiRenderer` поверх 16:9 видоискателя на Mesa RADV → readback.

use std::num::NonZeroU64;
use std::sync::Arc;

use camera_contract::control::{Control, ExposureTime, Iso};
use camera_screen::modes::CaptureMode;
use camera_screen::settings::AspectRatio;
use camera_screen::video::shutter_presets_for_fps;
use camera_screen::{
    CameraFacts, CheckedStorage, ManualExposureFacts, ManualExposureRanges, ManualExposureSupport, PanelState,
    RawSceneReadiness, ScreenAction, ScreenConfig, ShutterVisibility, VideoCommandId, VideoCommandKind,
    VideoCommandOutcome, VideoCommandSubmission, VideoFacts, VideoRecorderEvent, VideoRecorderUpdate,
};
use settings_contract::{AppSettings, PersistenceState, SettingsGeneration, SettingsSnapshot};
use shell_contract::orientation::DeviceOrientation;
use ui_core::geometry::Point;
use ui_draw::draw_list::DrawItem;
use ui_draw::icons::IconId;
use video_contract::{
    AssistantOverlayToggle, RecordingSpaceEstimate, RecordingState, SpaceStatus, StorageAvailability,
    StorageDestination, VideoAssistantFlags, VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode,
    ZebraThresholdIre,
};

use crate::driver::{SETTLE_MS, ScreenDriver, WIDTH_PX, live_facts};
use crate::golden_files::check_golden;
use crate::render_rig::{RenderRig, Snapshot, ViewfinderRectPx};
use crate::{SHUTTER_WINDOW, Window, focus_yellow, frame_rect_px, with_rig};

/// Красный цвет видеозатвора и таймера `#FE2F33` (с учётом линейного пространства и сглаживания краёв).
fn record_red(pixel: [f32; 3]) -> bool {
    pixel[0] > 0.65 && pixel[1] < 0.25 && pixel[2] < 0.25
}

pub(crate) fn render_video(rig: &mut RenderRig, driver: &ScreenDriver) -> Snapshot {
    let (x0, y0, x1, y1) = frame_rect_px(driver, AspectRatio::SixteenByNine);
    rig.render(
        driver.list(),
        ViewfinderRectPx {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        },
    )
}

fn shutter_ns(ns: u64) -> ExposureTime {
    ExposureTime::from_nonzero_nanos(NonZeroU64::new(ns).expect("ненулевая выдержка"))
}

fn iso(value: u32) -> Iso {
    Iso::new(value).expect("ненулевой ISO")
}

pub(crate) fn video_facts(recording_state: RecordingState, status: SpaceStatus, remaining_seconds: u64) -> VideoFacts {
    VideoFacts {
        recording_state,
        recorded_duration_us: 12_000_000,
        // Проверка штатного места записи: golden-экран пишет в `DCIM` (умолчание настроек).
        storage: Some(CheckedStorage {
            destination: StorageDestination::DefaultMediaStore,
            availability: StorageAvailability::Ready {
                free_bytes: 20 * 1024 * 1024 * 1024,
                total_bytes: 64 * 1024 * 1024 * 1024,
                label: "Internal".into(),
                is_removable_usb: false,
            },
        }),
        space_estimate: Some(RecordingSpaceEstimate {
            free_bytes: 20 * 1024 * 1024 * 1024,
            reserve_bytes: 1024 * 1024 * 1024,
            total_bitrate_bps: 50_000_000,
            remaining_seconds,
            status,
        }),
        video_still_in_flight: false,
        assistant_overlays: VideoAssistantFlags::default(),
        active_torch: None,
        raw_scene: None,
        raw_scene_readiness: RawSceneReadiness::NotArmed,
    }
}

fn manual_supported_facts() -> CameraFacts {
    CameraFacts {
        manual_exposure: ManualExposureFacts {
            shutter_control: Control::Auto,
            iso_control: Control::Auto,
            live_shutter: Some(shutter_ns(8_333_333)),
            live_iso: Some(iso(200)),
            support: ManualExposureSupport::Supported(ManualExposureRanges {
                min_shutter: shutter_ns(100_000),
                max_shutter: shutter_ns(1_000_000_000),
                min_iso: iso(100),
                max_iso: iso(6400),
            }),
        },
        ..live_facts()
    }
}

pub(crate) fn video_idle_driver() -> ScreenDriver {
    video_idle_driver_with(|_| {})
}

/// То же, но поверх видео-настроек эталона правится вся `AppSettings` (например, включается журнал `Debug`):
/// снимок один, поэтому формат `4K · 60 · LOG` не сбрасывается.
pub(crate) fn video_idle_driver_with(edit: impl FnOnce(&mut AppSettings)) -> ScreenDriver {
    let mut driver = ScreenDriver::new();
    driver.act(ScreenAction::CameraFactsChanged(manual_supported_facts()));
    let mut settings = AppSettings::default();
    settings.video.resolution = VideoResolution::Uhd4K;
    settings.video.fps = VideoFps::Fps60;
    settings.video.color = VideoColorProfile::LogAcescct;
    settings.video.view_assist = ViewAssistMode::Rec709Preview;
    edit(&mut settings);
    driver.act(ScreenAction::SettingsFactsChanged(Arc::new(SettingsSnapshot {
        generation: SettingsGeneration::INITIAL.next(),
        settings,
        persistence: PersistenceState::Saved,
        warnings: Vec::new(),
    })));
    driver.act(ScreenAction::ModeSelected(CaptureMode::Video));
    driver.act(ScreenAction::VideoFactsChanged(video_facts(
        RecordingState::Idle,
        SpaceStatus::Ok,
        4800,
    )));
    driver.run(SETTLE_MS);
    driver.drain_effects();
    driver
}

/// Ответ рекордера на старт записи: номер команды и `Accepted` (как их доставляет служба видеозаписи).
fn accept_start(driver: &mut ScreenDriver) {
    let start_id = VideoCommandId::from_raw(1);
    driver.act(ScreenAction::VideoCommandSubmitted {
        kind: VideoCommandKind::StartRecording,
        submission: VideoCommandSubmission::Submitted { id: start_id },
    });
    driver.act(ScreenAction::VideoRecorderUpdated(VideoRecorderUpdate {
        events: vec![VideoRecorderEvent::CommandFinished {
            id: start_id,
            kind: VideoCommandKind::StartRecording,
            outcome: VideoCommandOutcome::Accepted,
        }],
        snapshot: None,
    }));
    assert!(!driver.screen().state().video().is_start_pending(), "старт подтверждён");
}

fn top_pill_center_pt(driver: &ScreenDriver) -> Point {
    let layout = driver.screen().state().layout().expect("раскладка");
    let config = ScreenConfig::default().widgets;
    let shift = layout.bottom_anchor_shift_pt();
    config.video.format_pill_touch_rect(shift, 0.0).center()
}

fn pause_button_center_pt(driver: &ScreenDriver) -> Point {
    let layout = driver.screen().state().layout().expect("раскладка");
    let config = ScreenConfig::default().widgets;
    let shift = layout.bottom_anchor_shift_pt();
    config.video.pause_button_rect(&config.bottom, shift).center()
}

#[test]
fn video_idle() {
    with_rig(|rig| {
        let driver = video_idle_driver();
        let snapshot = render_video(rig, &driver);
        assert!(
            snapshot.count_in(SHUTTER_WINDOW, record_red) > 500,
            "в покое VIDEO затвор красный (#FE2F33)"
        );
        assert!(driver.icon_center_px(IconId::FlipCamera).is_some(), "Flip видим");
        check_golden("video_idle", &snapshot);
    });
}

#[test]
fn video_recording() {
    with_rig(|rig| {
        let mut driver = video_idle_driver();
        driver.act(ScreenAction::VideoFactsChanged(video_facts(
            RecordingState::Recording,
            SpaceStatus::LowWarning,
            180,
        )));
        driver.run(SETTLE_MS);
        let snapshot = render_video(rig, &driver);

        // Красный таймер по центру в верхней части экрана и красный внутренний квадрат затвора.
        let timer_window: Window = (370, 180, 710, 320);
        assert!(
            snapshot.count_in(timer_window, record_red) > 500,
            "во время записи горит красная капсула таймера"
        );
        assert!(
            snapshot.count_in(SHUTTER_WINDOW, record_red) > 400,
            "во время записи горит красный стоп-квадрат"
        );
        assert!(driver.icon_center_px(IconId::Pause).is_some(), "слева кнопка Pause");
        check_golden("video_recording", &snapshot);
    });
}

#[test]
fn video_paused() {
    with_rig(|rig| {
        let mut recording = video_idle_driver();
        recording.act(ScreenAction::ShutterTapped { at: recording.now() });
        // У golden-стенда нет рекордера: подтверждаем старт за него, иначе экран честно «запускается»
        // (таймер стоит, капсула приглушена) и пауза снималась бы с недоставленного старта.
        accept_start(&mut recording);
        recording.run(SETTLE_MS);
        let rec_shot = render_video(rig, &recording);

        let pause_pt = pause_button_center_pt(&recording);
        recording.tap(pause_pt);
        recording.run(SETTLE_MS);
        let paused_shot = render_video(rig, &recording);

        assert!(recording.icon_center_px(IconId::Play).is_some(), "на паузе слева Play");
        let left_button_window: Window = (60, 1950, 220, 2120);
        assert!(
            paused_shot.mean_difference_in(&rec_shot, left_button_window) > 0.005,
            "иконка паузы сменилась на Play"
        );
        check_golden("video_paused", &paused_shot);
    });
}

#[test]
fn video_starting() {
    with_rig(|rig| {
        let mut driver = video_idle_driver();
        driver.act(ScreenAction::ShutterTapped { at: driver.now() });
        driver.run(SETTLE_MS);
        assert!(
            driver.screen().state().video().is_start_pending(),
            "рекордер ещё не подтвердил старт"
        );
        let starting = render_video(rig, &driver);

        accept_start(&mut driver);
        driver.run(SETTLE_MS);
        let recording = render_video(rig, &driver);

        // Пока старт не подтверждён, капсула таймера приглушена: насыщенно-красных пикселей в ней нет.
        let timer_window: Window = (370, 180, 710, 320);
        assert!(
            starting.count_in(timer_window, record_red) < recording.count_in(timer_window, record_red) / 4,
            "до подтверждения капсула таймера приглушена, после — насыщенно-красная"
        );
        check_golden("video_starting", &starting);
    });
}

#[test]
fn video_format_popover() {
    with_rig(|rig| {
        let mut driver = video_idle_driver();
        let pill = top_pill_center_pt(&driver);
        driver.tap(pill);
        driver.run(SETTLE_MS);
        assert_eq!(driver.screen().state().panel(), PanelState::VideoFormatPopover);

        let snapshot = render_video(rig, &driver);
        let popover_window: Window = (20, 190, WIDTH_PX - 20, 740);
        assert!(
            snapshot.count_in(popover_window, focus_yellow) > 150,
            "выбранные опции формата (4K / 60 / LOG / View Assist) подсвечены жёлтым"
        );
        check_golden("video_format_popover", &snapshot);
    });
}

#[test]
fn video_manual_presets() {
    with_rig(|rig| {
        let mut driver = video_idle_driver();
        let manual_btn = driver
            .screen()
            .manual_exposure_touch_targets()
            .expect("раскладка")
            .button
            .center();
        driver.tap(manual_btn);
        driver.run(SETTLE_MS);
        assert_eq!(
            driver.screen().state().shutter_visibility(),
            ShutterVisibility::RaisedAboveCard
        );

        let preset_180 = shutter_presets_for_fps(VideoFps::Fps60)[1];
        driver.act(ScreenAction::ManualShutterPresetSelected(preset_180));
        let mut facts = manual_supported_facts();
        facts.manual_exposure.shutter_control = Control::Manual(preset_180.exposure);
        facts.manual_exposure.live_shutter = Some(preset_180.exposure);
        driver.act(ScreenAction::CameraFactsChanged(facts));
        driver.run(SETTLE_MS);

        let snapshot = render_video(rig, &driver);
        let presets_window: Window = (60, 1600, WIDTH_PX - 60, 1950);
        assert!(
            snapshot.count_in(presets_window, focus_yellow) > 50,
            "активный пресет выдержки 1/120 выделен жёлтым"
        );
        check_golden("video_manual_presets", &snapshot);
    });
}

#[test]
fn video_dual_cam_pip() {
    with_rig(|rig| {
        let idle = render_video(rig, &video_idle_driver());
        let mut driver = video_idle_driver();
        driver.act(ScreenAction::DualCamToggled(video_contract::DualCamToggle::On));
        driver.run(SETTLE_MS);
        assert!(driver.screen().state().pip().enabled());
        assert_eq!(driver.screen().state().effective_video_fps(), VideoFps::Fps30);
        assert!(
            driver.screen().state().pip_rect_in_surface().is_some(),
            "рамка PiP рассчитана"
        );
        assert!(
            driver.icon_center_px(IconId::DualCam).is_some(),
            "кнопка Dual-Cam рядом с плашкой формата горит жёлтым"
        );

        // Кнопка `Dual-Cam` рядом с плашкой формата: в покое значок белый, при включённом режиме — жёлтый.
        let dual_cam_button_window: Window = (370, 260, 490, 390);
        let snapshot = render_video(rig, &driver);
        assert!(
            snapshot.count_in(dual_cam_button_window, focus_yellow) > 50,
            "включённый Dual-Cam: значок кнопки жёлтый"
        );
        assert!(
            idle.count_in(dual_cam_button_window, focus_yellow) < 10,
            "выключенный Dual-Cam: значок кнопки не жёлтый"
        );
        check_golden("video_dual_cam_pip", &snapshot);
    });
}

#[test]
fn video_landscape() {
    with_rig(|rig| {
        let mut driver = video_idle_driver();
        driver.act(ScreenAction::DeviceOrientationChanged(DeviceOrientation::LandscapeLeft));
        driver.act(ScreenAction::VideoAssistantOverlaysChanged(VideoAssistantFlags {
            manual_focus_overlay: AssistantOverlayToggle::On,
            zebra_ire: Some(ZebraThresholdIre::try_from(95u8).expect("95 IRE")),
            focus_peaking: AssistantOverlayToggle::Off,
        }));
        driver.run(SETTLE_MS);
        assert!((driver.screen().state().icon_rotation_clockwise_degrees() - 90.0).abs() < 0.5);
        assert!(
            driver.list().leaf_items().any(|item| match item {
                DrawItem::Icon(icon) => icon.transform.b.abs() > 0.5,
                _ => false,
            }),
            "иконки повернулись на 90° в альбомной ориентации"
        );
        let snapshot = render_video(rig, &driver);
        check_golden("video_landscape", &snapshot);
    });
}
