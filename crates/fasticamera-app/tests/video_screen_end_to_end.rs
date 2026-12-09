//! Сквозной хост-тест UI и продуктового пайплайна режима `VIDEO` и `QuickTake` (сессия 10):
//! палец / действие → `CameraScreenSource` → `EffectExecutor` → `ProductVideoPort` →
//! `ProductVideoRecorder` + `SettingsRuntime` (`SettingsStore`) → `VideoFactsChanged` / `SettingsFactsChanged`.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "в сквозных тестах падение и есть сигнал о провале"
)]

#[allow(dead_code)]
#[path = "video_recording_end_to_end/fakes.rs"]
mod video_fakes;

use std::sync::Arc;
use std::time::Duration;

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_android::BackendDiagnostics;
use camera_contract::fixtures::oneplus11_visible_cameras;
use camera_contract::zoom::LensIntentChannel;
use camera_core::CameraHandle;
use camera_core::fake::FakeBackendControl;
use camera_screen::modes::CaptureMode;
use camera_screen::shutter::ShotRequest;
use camera_screen::{CameraScreen, ScreenAction, ScreenConfig, ScreenLayout, ScreenTouch};
use fasticamera::app_settings::SettingsWiring;
use fasticamera::app_settings::engine_port::HandleEnginePort;
use fasticamera::camera_config::CameraConfig;
use fasticamera::camera_screen_capture::{CaptureService, SubmitOutcome};
use fasticamera::camera_screen_effects::{EffectExecutor, EffectTargets, HandleCameraPort};
use fasticamera::camera_screen_facts::EngineFactsSource;
use fasticamera::camera_screen_input::{InputDelivery, ScreenInputSender, screen_input_channel};
use fasticamera::camera_screen_service::SilentShutterSound;
use fasticamera::camera_screen_source::{
    CameraScreenSource, GravityLink, ModeKind, PanelKind, ScreenBoard, ScreenReport, ScreenSourceParts, ShutterActivity,
};
use fasticamera::camera_screen_video::ProductVideoPort;
use fasticamera::camera_service::CameraServices;
use fasticamera::camera_wiring::{CameraBackendParts, start_camera};
use fasticamera::look_white_stops::LookWhiteStopsWatcher;
use fasticamera::raw_stream_services::RawStreamServices;
use fasticamera::scope_labels::ScopeLabelsWatcher;
use fasticamera::still_plan_settings::StillPlanSettingsSource;
use fasticamera::video_recording::{ProductVideoRecorder, VideoStillPlatformServices};
use look_contract::LookRecipe;
use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::SurfaceSize;
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};
use ui_core::geometry::Point;
use ui_draw::frame_source::{BackdropContinuity, UiFrameRequest, UiFrameSource};
use ui_draw::geometry::PxSize;
use ui_kit::tokens::UiKitTokens;
use video_contract::{VideoColorProfile, VideoDeviceLimits, VideoFps, VideoResolution, ViewAssistMode};

use video_fakes::{FakeClock, FakeRender, FakeShellPlatform, FakeStillPlatform, RecordingPlatformBridge};

const SURFACE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};
const SURFACE_WIDTH_PT: f32 = 440.0;
const UI_FRAME_MS: i64 = 16;
const WAIT: Duration = Duration::from_secs(10);
const FRAME_INTERVAL: Duration = Duration::from_nanos(16_666_667);

struct NoCapture;
impl CaptureService for NoCapture {
    fn submit(&self, _request: ShotRequest, _look: LookRecipe, _now: MonotonicNanos) -> SubmitOutcome {
        SubmitOutcome::Accepted
    }
}

struct VideoScreenStand {
    _services: CameraServices,
    handle: CameraHandle,
    control: Arc<FakeBackendControl>,
    source: CameraScreenSource,
    sender: ScreenInputSender,
    board: Arc<ScreenBoard>,
    store: SettingsStore,
    platform: Arc<FakeShellPlatform>,
    still_platform: Arc<FakeStillPlatform>,
    clock: Arc<FakeClock>,
    ui_frame_index: i64,
}

impl VideoScreenStand {
    fn start() -> Self {
        let control = FakeBackendControl::new();
        control.set_cameras(oneplus11_visible_cameras());
        let services = start_camera(
            &CameraConfig::default(),
            CameraBackendParts {
                factory: control.factory(),
                diagnostics: Arc::new(BackendDiagnostics::new(4)),
                raw_stream: RawStreamServices::detached(),
            },
        );
        let handle = services.running().expect("движок запущен").handle().clone();

        let platform = Arc::new(FakeShellPlatform::new(32 * 1024 * 1024 * 1024));
        let recorder_bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
        let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
        let clock = Arc::new(FakeClock::new(1_000_000));
        let still_platform = Arc::new(FakeStillPlatform::new());
        let shutter_sound = Arc::new(SilentShutterSound::default());

        let recorder = ProductVideoRecorder::new(
            recorder_bridge,
            Arc::clone(&platform) as Arc<dyn shell_contract::commands::ShellCommands>,
            Arc::clone(&platform) as Arc<dyn shell_contract::haptics::HapticsService>,
            shutter_sound.clone(),
            Arc::clone(&render) as Arc<dyn fasticamera::viewfinder_control::RenderControl>,
            Arc::clone(&clock) as Arc<dyn video_output::ClockPort>,
        )
        .with_camera(handle.clone())
        .with_still_services(VideoStillPlatformServices {
            media_store: Arc::clone(&still_platform) as Arc<dyn shell_contract::still_media::MediaStoreService>,
            heif: Arc::clone(&still_platform) as Arc<dyn shell_contract::still_media::HeifEncoderService>,
            jpeg: Arc::clone(&still_platform) as Arc<dyn shell_contract::still_media::JpegCompressor>,
        });

        let video_port = ProductVideoPort::new(
            recorder,
            Arc::clone(&render) as Arc<dyn fasticamera::gpu_services::RenderStatusSource>,
            VideoDeviceLimits::default(),
        );

        let store_cfg = StoreConfig {
            mode: StoreMode::InMemory,
            ..StoreConfig::default()
        };
        let opened = SettingsStore::open(
            std::env::temp_dir().as_path(),
            &store_cfg,
            LegacyWhiteSource::UnavailableThisRun,
        )
        .expect("in-memory store");
        let store = opened.store;
        let wiring = SettingsWiring {
            store: store.clone(),
            still_plan: StillPlanSettingsSource::default(),
        };
        let settings_runtime = wiring.runtime_for_screen(
            Box::new(HandleEnginePort::new(handle.clone())),
            Arc::clone(&render) as Arc<dyn fasticamera::viewfinder_control::RenderControl>,
        );

        let (sender, receiver) = screen_input_channel(64);
        let board = Arc::new(ScreenBoard::default());
        let executor = EffectExecutor::new(EffectTargets {
            camera: Box::new(HandleCameraPort::new(handle.clone())),
            haptics: Arc::clone(&platform) as Arc<dyn shell_contract::haptics::HapticsService>,
            commands: Arc::clone(&platform) as Arc<dyn shell_contract::commands::ShellCommands>,
            render: Arc::clone(&render) as Arc<dyn fasticamera::viewfinder_control::RenderControl>,
            capture: Arc::new(NoCapture),
            shutter_sound,
            lens: LensIntentChannel::new(),
            look: None,
        })
        .with_settings(settings_runtime)
        .with_video(Box::new(video_port));

        let screen = CameraScreen::new(
            ScreenConfig::default(),
            UiKitTokens::default(),
            ui_core::time::MotionPreference::Full,
        )
        .expect("экран");
        let source = CameraScreenSource::new(ScreenSourceParts {
            look_white_stops: LookWhiteStopsWatcher::silent(),
            scope_labels: ScopeLabelsWatcher::silent(),
            screen,
            input: receiver,
            facts: Box::new(EngineFactsSource::new(handle.clone())),
            look_facts: None,
            gravity: GravityLink::Unavailable {
                reason: "e2e тест".to_owned(),
            },
            executor,
            board: Arc::clone(&board),
            report_min_interval: Duration::ZERO,
        });

        sender.send_action(ScreenAction::SurfaceResized(SURFACE));
        handle.enter_foreground().expect("вход на передний план");
        handle
            .wait_until_status(WAIT, |status| status.state.name() == "streaming")
            .expect("поток пошёл");

        let mut stand = Self {
            _services: services,
            handle,
            control,
            source,
            sender,
            board,
            store,
            platform,
            still_platform,
            clock,
            ui_frame_index: 0,
        };
        stand.complete_camera_frames(2);
        stand.ui_frames(4);
        stand
    }

    fn complete_camera_frames(&self, count: u64) {
        for _ in 0..count {
            let before = self.handle.status().stream.results_completed;
            self.control.complete_frames(1, FRAME_INTERVAL);
            self.handle
                .wait_until_status(WAIT, |status| status.stream.results_completed > before)
                .expect("движок получил результат кадра");
        }
    }

    fn ui_frames(&mut self, count: usize) {
        for _ in 0..count {
            self.ui_frame_index += 1;
            self.clock.advance_ms(UI_FRAME_MS as u64);
            let request = UiFrameRequest {
                present_time: MonotonicNanos::from_nanos(self.ui_frame_index * UI_FRAME_MS * 1_000_000),
                logical_size: PxSize::new(SURFACE.width_px as f32, SURFACE.height_px as f32),
                px_per_pt: SURFACE.width_px as f32 / SURFACE_WIDTH_PT,
                backdrop: BackdropContinuity::Live,
            };
            self.source.produce_frame(&request).expect("кадр экрана");
        }
    }

    fn report(&self) -> ScreenReport {
        self.board.latest().expect("отчёт экрана опубликован")
    }

    fn send_action(&mut self, action: ScreenAction) {
        assert_eq!(self.sender.send_action(action), InputDelivery::Queued);
        self.ui_frames(3);
    }

    fn touch(&mut self, phase: TouchPhase, point_pt: Point) {
        let px_per_pt = f64::from(SURFACE.width_px) / f64::from(SURFACE_WIDTH_PT);
        let time = MonotonicNanos::from_nanos((self.ui_frame_index + 1) * UI_FRAME_MS * 1_000_000);
        assert_eq!(
            self.sender.send_touch(ScreenTouch::Sample(TouchSample {
                pointer: PointerId::new(0),
                phase,
                position: SurfacePoint {
                    x_px: (point_pt.x * px_per_pt) as f32,
                    y_px: (point_pt.y * px_per_pt) as f32,
                },
                time,
            })),
            InputDelivery::Queued
        );
    }

    fn tap(&mut self, point: Point) {
        self.touch(TouchPhase::Began, point);
        self.ui_frames(3);
        self.touch(TouchPhase::Ended, point);
        self.ui_frames(3);
    }

    fn hold_and_drag(&mut self, from: Point, to: Point, hold_ms: i64) {
        let hold_frames = ((hold_ms + UI_FRAME_MS - 1) / UI_FRAME_MS) as usize;
        self.touch(TouchPhase::Began, from);
        self.ui_frames(hold_frames);
        for step in 1..=6 {
            let t = step as f64 / 6.0;
            self.touch(
                TouchPhase::Moved,
                Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t),
            );
            self.ui_frames(1);
        }
        self.touch(TouchPhase::Ended, to);
        self.ui_frames(3);
    }

    fn layout(&self) -> ScreenLayout {
        ScreenLayout::new(&ScreenConfig::default().layout, SURFACE).expect("раскладка")
    }

    fn shutter_center_pt(&self) -> Point {
        let cfg = &ScreenConfig::default().widgets;
        let layout = self.layout();
        let shift = layout.bottom_anchor_shift_pt();
        Point::new(cfg.bottom.shutter_center_x_pt, cfg.bottom.shutter_center_y_pt + shift)
    }

    fn pause_center_pt(&self) -> Point {
        let cfg = &ScreenConfig::default().widgets;
        let shift = self.layout().bottom_anchor_shift_pt();
        cfg.video.pause_button_rect(&cfg.bottom, shift).center()
    }

    fn photo_center_pt(&self) -> Point {
        let cfg = &ScreenConfig::default().widgets;
        let shift = self.layout().bottom_anchor_shift_pt();
        cfg.video.photo_button_rect(&cfg.bottom, shift).center()
    }
}

#[test]
fn video_mode_format_popover_recording_still_pause_and_quicktake_end_to_end() {
    let mut stand = VideoScreenStand::start();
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
    assert!(
        stand
            .platform
            .events()
            .iter()
            .any(|e| e.contains("view_assist:Rec709Preview")),
        "ViewAssist применён на рендере"
    );

    // Закрываем поповер и запускаем запись настоящим тапом по затвору.
    let shutter = stand.shutter_center_pt();
    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Recording);

    // Пауза → Резюме настоящими тапами по левой кнопке.
    let pause_pt = stand.pause_center_pt();
    stand.tap(pause_pt);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Paused);

    stand.tap(pause_pt);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Recording);

    // Неблокирующее фото во время видеозаписи правой кнопкой.
    let photo_pt = stand.photo_center_pt();
    stand.tap(photo_pt);
    stand.ui_frames(10);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Recording);
    assert_eq!(
        stand.still_platform.published.lock().unwrap().len(),
        1,
        "видеофото сохранено в MediaStore без остановки записи"
    );

    // Остановка видеозаписи тапом по затвору.
    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);

    // 2. Переходим обратно в PHOTO и проверяем QuickTake (удержание + замок вправо + стоп).
    stand.send_action(ScreenAction::ModeSelected(CaptureMode::Photo));
    assert_eq!(stand.report().state.mode, ModeKind::Photo);

    let locked_pt = Point::new(shutter.x + cfg.quicktake_track_length_pt, shutter.y);
    stand.hold_and_drag(shutter, locked_pt, 450);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::RecordingLocked);

    stand.tap(shutter);
    assert_eq!(stand.report().state.shutter_activity, ShutterActivity::Idle);

    let events = stand.platform.events();
    let finish_count = events.iter().filter(|e| *e == "encoder:finish").count();
    let fg_stop_count = events.iter().filter(|e| *e == "fg:stop").count();
    assert_eq!(
        finish_count, 2,
        "оба ролика (VIDEO и QuickTake) финализированы: {events:?}"
    );
    assert_eq!(fg_stop_count, 2, "ForegroundService остановлен после обеих записей");
}
