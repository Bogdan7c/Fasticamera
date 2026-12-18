//! Стенд «настоящий экран + настоящая служба видеозаписи + настоящие настройки» для проверок плана записи.
//!
//! Путь тот же, что на телефоне: действие/палец → `CameraScreenSource` → `EffectExecutor` → `SettingsRuntime` /
//! `VideoControlPort` → поток службы видеозаписи → `ProductVideoRecorder` → фейки платформы. Стенд ничего не
//! подставляет вместо решений продукта: он только даёт тесту глаза (журнал открытий кодера, взводов рендера,
//! команд движку) и руки (нажатия на затвор, строки страницы настроек).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_android::BackendDiagnostics;
use camera_contract::fixtures::oneplus11_visible_cameras;
use camera_contract::three_a::VideoAutoLowLightFps;
use camera_core::CameraHandle;
use camera_core::fake::FakeBackendControl;
use camera_screen::modes::CaptureMode;
use camera_screen::shutter::ShotRequest;
use camera_screen::{CameraScreen, ScreenAction, ScreenConfig, ScreenLayout, ScreenTouch, VideoAlert};
use fasticamera::app_settings::SettingsWiring;
use fasticamera::app_settings::delivery::Delivery;
use fasticamera::app_settings::engine_port::{EngineSettingsPort, HandleEnginePort};
use fasticamera::camera_config::CameraConfig;
use fasticamera::camera_screen_capture::{CaptureService, SubmitOutcome};
use fasticamera::camera_screen_effects::{EffectExecutor, EffectTargets, HandleCameraPort};
use fasticamera::camera_screen_facts::EngineFactsSource;
use fasticamera::camera_screen_input::{InputDelivery, ScreenInputSender, screen_input_channel};
use fasticamera::camera_screen_saf_effects::SafResultToScreen;
use fasticamera::camera_screen_service::SilentShutterSound;
use fasticamera::camera_screen_source::{
    CameraScreenSource, GravityLink, ScreenBoard, ScreenReport, ScreenSourceParts, ShutterActivity,
};
use fasticamera::camera_screen_video::{RecordedVideoJournal, VideoPortContext};
use fasticamera::camera_service::CameraServices;
use fasticamera::camera_wiring::{CameraBackendParts, start_camera};
use fasticamera::look_white_stops::LookWhiteStopsWatcher;
use fasticamera::raw_stream_services::RawStreamServices;
use fasticamera::saf_picker_broker::SafPickerBroker;
use fasticamera::scope_labels::ScopeLabelsWatcher;
use fasticamera::still_plan_settings::StillPlanSettingsSource;
use fasticamera::text_effects::TextResultToScreen;
use fasticamera::text_input_broker::TextInputBroker;
use fasticamera::video_control::{VideoControlService, VideoControlTiming, VideoRecorderDriver};
use fasticamera::video_recording::ProductVideoRecorder;
use look_contract::LookRecipe;
use render_loop::viewfinder::{VideoArmSpec, VideoProbeCommandKind};
use shell_contract::clock::MonotonicNanos;
use shell_contract::saf_storage::{
    PersistedSafTree, SafDirectoryProbe, SafPickRequest, SafStorageService, SafVolumeExpectation,
};
use shell_contract::surface::SurfaceSize;
use shell_contract::text_input::{TextInputService, TextRequest};
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};
use shell_contract::video_recorder::VideoRecorderSpec;
use ui_core::geometry::Point;
use ui_draw::frame_source::{BackdropContinuity, UiFrameRequest, UiFrameSource};
use ui_draw::geometry::PxSize;
use ui_kit::tokens::UiKitTokens;
use video_contract::VideoDeviceLimits;

/// Момент (boottime, нс), с которого начинаются готовые видеопакеты `RustMuxFakeSession` (их первая метка — 1 с).
/// Микрофон и часы стенда стартуют с него же, иначе муксер сочтёт звук «до начала видео» и отбросит.
const MEDIA_ORIGIN_BOOTTIME_NS: i64 = 1_000_000_000;

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform};
use super::recorder_bridge::PlanRecorderBridge;

pub const SURFACE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};
const SURFACE_WIDTH_PT: f32 = 440.0;
const UI_FRAME_MS: i64 = 16;
/// Сколько тест ждёт асинхронного исхода службы, прежде чем признать провал.
pub const WAIT: Duration = Duration::from_secs(10);
const FRAME_INTERVAL: Duration = Duration::from_nanos(16_666_667);
/// Пауза между кадрами при ожидании асинхронного исхода (служба работает на своём потоке).
const PUMP_STEP: Duration = Duration::from_millis(2);
/// Затишье склейки правок перед перевзводом превью: короче ожидания теста, длиннее пачки правок подряд.
const ARM_SETTLE: Duration = Duration::from_millis(40);

struct NoCapture;
impl CaptureService for NoCapture {
    fn submit(&self, _request: ShotRequest, _look: LookRecipe, _now: MonotonicNanos) -> SubmitOutcome {
        SubmitOutcome::Accepted
    }
}

/// Порт настроек к движку, который запоминает, что именно настройки велели движку (и передаёт команду настоящему).
struct RecordingEnginePort {
    inner: HandleEnginePort,
    low_light_commands: Arc<Mutex<Vec<VideoAutoLowLightFps>>>,
    motion_cap_commands: Arc<Mutex<Vec<camera_contract::three_a::MotionShutterCap>>>,
}

impl EngineSettingsPort for RecordingEnginePort {
    fn set_flicker_protection(&self, setting: camera_contract::three_a::FlickerProtectionSetting) -> Delivery {
        self.inner.set_flicker_protection(setting)
    }
    fn set_low_light_priority(&self, priority: camera_contract::three_a::LowLightPriority) -> Delivery {
        self.inner.set_low_light_priority(priority)
    }
    fn set_photo_auto_max_shutter(&self, max_shutter: camera_contract::control::ExposureTime) -> Delivery {
        self.inner.set_photo_auto_max_shutter(max_shutter)
    }
    fn set_white_resume_rule(&self, rule: camera_core::white::WhiteResumeRule) -> Delivery {
        self.inner.set_white_resume_rule(rule)
    }
    fn set_white_follow_speed(&self, speed: camera_core::white::WhiteFollowSpeed) -> Delivery {
        self.inner.set_white_follow_speed(speed)
    }
    fn set_streaming_pause(&self, pause: camera_core::StreamingPause) -> Delivery {
        self.inner.set_streaming_pause(pause)
    }
    fn set_video_auto_low_light_fps(&self, mode: VideoAutoLowLightFps) -> Delivery {
        self.low_light_commands.lock().unwrap().push(mode);
        self.inner.set_video_auto_low_light_fps(mode)
    }
    fn set_video_motion_shutter_cap(&self, cap: camera_contract::three_a::MotionShutterCap) -> Delivery {
        self.motion_cap_commands.lock().unwrap().push(cap);
        self.inner.set_video_motion_shutter_cap(cap)
    }
}

/// Мгновенный ответ «платформы» на диалог ввода (см. `FakeTextShell::reply_inside_request`).
type TextReply = Box<dyn Fn(&TextRequest) + Send + Sync>;
/// Мгновенный ответ «платформы» на пикер (см. `FakeSafStorage::reply_inside_request`).
type SafReply = Box<dyn Fn(&SafPickRequest) + Send + Sync>;

/// Ввод с клавиатуры: запросы системе запоминаются, ответ тест доставляет сам.
#[derive(Default)]
pub struct FakeTextShell {
    pub requests: Mutex<Vec<TextRequest>>,
    /// Ответ, который «платформа» даёт ПРЯМО ВНУТРИ вызова диалога (до того, как исполнитель вернёт экрану номер).
    reply_inside_request: Mutex<Option<TextReply>>,
}

impl FakeTextShell {
    /// Платформа отвечает на диалог сразу, внутри самого вызова (сверхбыстрый ответ).
    pub fn reply_inside_request(&self, reply: impl Fn(&TextRequest) + Send + Sync + 'static) {
        *self.reply_inside_request.lock().unwrap() = Some(Box::new(reply));
    }
}

impl TextInputService for FakeTextShell {
    fn request_text(&self, request: &TextRequest) -> shell_contract::commands::CommandOutcome {
        self.requests.lock().unwrap().push(request.clone());
        if let Some(reply) = self.reply_inside_request.lock().unwrap().as_ref() {
            reply(request);
        }
        shell_contract::commands::CommandOutcome::Queued
    }
}

/// Системный выбор папки/USB: запросы запоминаются; подключён ли USB, решает тест.
pub struct FakeSafStorage {
    pub requests: Mutex<Vec<SafPickRequest>>,
    /// Каталоги, право на которые экран велел отпустить (по порядку).
    pub released: Mutex<Vec<String>>,
    /// Что ответить на просьбу отпустить право (по умолчанию — принято).
    release_outcome: Mutex<shell_contract::commands::CommandOutcome>,
    /// Ответ, который «платформа» даёт ПРЯМО ВНУТРИ вызова пикера (до того, как исполнитель вернёт экрану номер).
    reply_inside_request: Mutex<Option<SafReply>>,
    usb_connected: std::sync::atomic::AtomicBool,
}

impl FakeSafStorage {
    fn new(usb_connected: bool) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            released: Mutex::new(Vec::new()),
            release_outcome: Mutex::new(shell_contract::commands::CommandOutcome::Queued),
            reply_inside_request: Mutex::new(None),
            usb_connected: std::sync::atomic::AtomicBool::new(usb_connected),
        }
    }

    /// Каталоги, право на которые отпущено.
    pub fn released_trees(&self) -> Vec<String> {
        self.released.lock().unwrap().clone()
    }

    /// Платформа отвечает на следующие просьбы отпустить право этим итогом постановки.
    pub fn set_release_outcome(&self, outcome: shell_contract::commands::CommandOutcome) {
        *self.release_outcome.lock().unwrap() = outcome;
    }

    /// Платформа отвечает на пикер сразу, внутри самого вызова (сверхбыстрый ответ).
    pub fn reply_inside_request(&self, reply: impl Fn(&SafPickRequest) + Send + Sync + 'static) {
        *self.reply_inside_request.lock().unwrap() = Some(Box::new(reply));
    }

    pub fn set_usb_connected(&self, connected: bool) {
        self.usb_connected
            .store(connected, std::sync::atomic::Ordering::Release);
    }
}

impl SafStorageService for FakeSafStorage {
    fn request_directory_tree(&self, request: &SafPickRequest) -> shell_contract::commands::CommandOutcome {
        self.requests.lock().unwrap().push(request.clone());
        if let Some(reply) = self.reply_inside_request.lock().unwrap().as_ref() {
            reply(request);
        }
        shell_contract::commands::CommandOutcome::Queued
    }

    fn inspect_directory_tree(&self, _uri: &str, expectation: SafVolumeExpectation) -> SafDirectoryProbe {
        let connected = self.usb_connected.load(std::sync::atomic::Ordering::Acquire);
        match (expectation, connected) {
            (SafVolumeExpectation::RemovableUsb, false) => SafDirectoryProbe::VolumeDisconnected {
                reason: "USB OTG drive detached".to_owned(),
            },
            _ => SafDirectoryProbe::Ready {
                label: "SanDisk".to_owned(),
                is_removable_usb: expectation == SafVolumeExpectation::RemovableUsb,
                free_bytes: 20_000_000_000,
                total_bytes: 64_000_000_000,
            },
        }
    }

    fn list_persisted_trees(&self) -> Vec<PersistedSafTree> {
        Vec::new()
    }

    fn release_persisted_grant(&self, tree_uri: &str) -> shell_contract::commands::CommandOutcome {
        let outcome = *self.release_outcome.lock().unwrap();
        if outcome == shell_contract::commands::CommandOutcome::Queued {
            self.released.lock().unwrap().push(tree_uri.to_owned());
        }
        outcome
    }
}

/// Как собрать стенд.
pub struct StandConfig {
    /// Хранилище настроек (по умолчанию — в памяти; для проверок перезапуска — файловое).
    pub store: Option<SettingsStore>,
    /// Подключён ли USB OTG к моменту старта.
    pub usb_connected: bool,
    /// Частота синуса «микрофона», Гц.
    pub tone_hz: f64,
}

impl Default for StandConfig {
    fn default() -> Self {
        Self {
            store: None,
            usb_connected: false,
            tone_hz: super::audio_fakes::DEFAULT_TONE_HZ,
        }
    }
}

/// Что записал один ролик глазами платформы и рендера.
pub struct RecordedClip {
    /// Спецификация, с которой открылся кодер: это и есть «план записи» для платформы.
    pub spec: VideoRecorderSpec,
    /// Спецификация взведённого видеопути, на которую кодер подключился.
    pub armed: VideoArmSpec,
    /// Файл ролика, если его писал Rust-муксер (`.mov` или Rust `.mp4`).
    pub file: Option<std::path::PathBuf>,
}

pub struct Stand {
    _services: CameraServices,
    pub handle: CameraHandle,
    pub control: Arc<FakeBackendControl>,
    source: CameraScreenSource,
    sender: ScreenInputSender,
    board: Arc<ScreenBoard>,
    pub store: SettingsStore,
    pub platform: Arc<FakeShellPlatform>,
    pub recorder_bridge: Arc<PlanRecorderBridge>,
    pub render: Arc<FakeRender>,
    pub audio_capture: Arc<super::audio_fakes::FakeAudioCaptureService>,
    pub text_shell: Arc<FakeTextShell>,
    pub text_broker: TextInputBroker,
    pub saf_shell: Arc<FakeSafStorage>,
    pub saf_broker: SafPickerBroker,
    pub clock: Arc<FakeClock>,
    pub journal: RecordedVideoJournal,
    /// Что настройки велели движку по `Auto Low Light FPS` (по порядку).
    pub low_light_commands: Arc<Mutex<Vec<VideoAutoLowLightFps>>>,
    /// Что настройки велели движку по потолку выдержки видео ради резкости (по порядку).
    pub motion_cap_commands: Arc<Mutex<Vec<camera_contract::three_a::MotionShutterCap>>>,
    ui_frame_index: i64,
    /// Служба видеозаписи; поле объявлено последним, чтобы источник экрана (и его порт) ушёл раньше неё.
    _video: VideoControlService,
}

impl Stand {
    pub fn start() -> Self {
        Self::start_with(StandConfig::default())
    }

    pub fn start_with(config: StandConfig) -> Self {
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
        let recorder_bridge = Arc::new(PlanRecorderBridge::new(Arc::clone(&platform)));
        let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
        let clock = Arc::new(FakeClock::new(MEDIA_ORIGIN_BOOTTIME_NS));
        let saf_shell = Arc::new(FakeSafStorage::new(config.usb_connected));
        let text_shell = Arc::new(FakeTextShell::default());
        let audio_capture = Arc::new(
            super::audio_fakes::FakeAudioCaptureService::new(MEDIA_ORIGIN_BOOTTIME_NS).with_tone_hz(config.tone_hz),
        );
        let journal = RecordedVideoJournal::default();

        let recorder = ProductVideoRecorder::new(
            Arc::clone(&recorder_bridge) as Arc<dyn shell_contract::video_recorder::VideoRecorderService>,
            Arc::clone(&platform) as Arc<dyn shell_contract::commands::ShellCommands>,
            Arc::clone(&platform) as Arc<dyn shell_contract::haptics::HapticsService>,
            Arc::clone(&platform) as Arc<dyn shell_contract::still_media::ShutterSoundService>,
            Arc::clone(&render) as Arc<dyn fasticamera::viewfinder_control::RenderControl>,
            Arc::clone(&clock) as Arc<dyn video_output::ClockPort>,
        )
        .with_camera(handle.clone())
        .with_render_status(Arc::clone(&render) as Arc<dyn fasticamera::gpu_services::RenderStatusSource>)
        .with_audio_capture(Arc::clone(&audio_capture) as Arc<dyn shell_contract::audio_capture::AudioCaptureService>)
        .with_saf_storage(Arc::clone(&saf_shell) as Arc<dyn SafStorageService>);

        let driver = VideoRecorderDriver::new(
            recorder,
            Arc::clone(&render) as Arc<dyn fasticamera::gpu_services::RenderStatusSource>,
            VideoDeviceLimits::oneplus_cph2447(),
        )
        .with_journal(journal.clone());

        let store = config.store.unwrap_or_else(|| {
            SettingsStore::open(
                std::env::temp_dir().as_path(),
                &StoreConfig {
                    mode: StoreMode::InMemory,
                    ..StoreConfig::default()
                },
                LegacyWhiteSource::UnavailableThisRun,
            )
            .expect("хранилище настроек в памяти")
            .store
        });
        let wiring = SettingsWiring {
            store: store.clone(),
            still_plan: StillPlanSettingsSource::default(),
            flight_recorder: fasticamera::flight_recorder::FlightRecorderLink::unavailable(
                "в тесте журнал не подключён",
            ),
            scene_stream: None,
        };
        let low_light_commands = Arc::new(Mutex::new(Vec::new()));
        let motion_cap_commands = Arc::new(Mutex::new(Vec::new()));
        let settings_runtime = wiring.runtime_for_screen(
            Box::new(RecordingEnginePort {
                inner: HandleEnginePort::new(handle.clone()),
                low_light_commands: Arc::clone(&low_light_commands),
                motion_cap_commands: Arc::clone(&motion_cap_commands),
            }),
            Arc::clone(&render) as Arc<dyn fasticamera::viewfinder_control::RenderControl>,
        );
        let initial_video = VideoPortContext {
            settings: store.snapshot().settings.video.clone(),
            ..VideoPortContext::default()
        };
        let video = VideoControlService::spawn(
            driver,
            initial_video,
            VideoControlTiming {
                recording_poll: Duration::from_millis(10),
                preview_arm_settle: ARM_SETTLE,
                ..VideoControlTiming::default()
            },
        )
        .expect("служба видеозаписи");

        let (sender, receiver) = screen_input_channel(128);
        let text_broker = TextInputBroker::new(Arc::clone(&text_shell) as Arc<dyn TextInputService>);
        text_broker.set_sink(Arc::new(TextResultToScreen::new(sender.injector())));
        let saf_broker = SafPickerBroker::new(Arc::clone(&saf_shell) as Arc<dyn SafStorageService>);
        saf_broker.set_sink(Arc::new(SafResultToScreen::new(sender.injector())));

        let board = Arc::new(ScreenBoard::default());
        let executor = EffectExecutor::new(EffectTargets {
            camera: Box::new(HandleCameraPort::new(handle.clone())),
            haptics: Arc::clone(&platform) as Arc<dyn shell_contract::haptics::HapticsService>,
            commands: Arc::clone(&platform) as Arc<dyn shell_contract::commands::ShellCommands>,
            render: Arc::clone(&render) as Arc<dyn fasticamera::viewfinder_control::RenderControl>,
            capture: Arc::new(NoCapture),
            shutter_sound: Arc::new(SilentShutterSound::default()),
            lens: services.lens_intents().clone(),
            look: None,
        })
        .with_text_input(text_broker.clone())
        .with_saf_picker(saf_broker.clone())
        .with_settings(settings_runtime)
        .with_video(Box::new(video.attach_screen()));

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
                reason: "e2e".to_owned(),
            },
            executor,
            board: Arc::clone(&board),
            report_min_interval: Duration::ZERO,
        });

        sender.send_action(ScreenAction::SurfaceResized(SURFACE));
        handle.enter_foreground().expect("передний план");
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
            recorder_bridge,
            render,
            audio_capture,
            text_shell,
            text_broker,
            saf_shell,
            saf_broker,
            clock,
            journal,
            low_light_commands,
            motion_cap_commands,
            ui_frame_index: 0,
            _video: video,
        };
        stand.complete_camera_frames(2);
        stand.ui_frames(4);
        stand
    }

    // ---- Время и кадры ----------------------------------------------------------------------------------------

    pub fn complete_camera_frames(&self, count: u64) {
        for _ in 0..count {
            let before = self.handle.status().stream.results_completed;
            self.control.complete_frames(1, FRAME_INTERVAL);
            self.handle
                .wait_until_status(WAIT, |status| status.stream.results_completed > before)
                .expect("кадр камеры дошёл до движка");
        }
    }

    pub fn ui_frames(&mut self, count: usize) {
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

    /// Крутит кадры, пока условие не выполнится (служба отвечает асинхронно); паникует по таймауту с отчётом экрана.
    pub fn pump_until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "не дождались: {what}; отчёт: {:?}",
                self.report().state
            );
            self.ui_frames(1);
            std::thread::sleep(PUMP_STEP);
        }
    }

    /// Состояние экрана глазами теста (уведомления страницы настроек и тому подобное).
    pub fn screen_state(&self) -> &camera_screen::ScreenState {
        self.source.screen_state()
    }

    /// Писатель во вход экрана «со стороны платформы»: им отвечают фейки платформы.
    pub fn input_injector(&self) -> fasticamera::camera_screen_input::ScreenInputInjector {
        self.sender.injector()
    }

    /// Забивает очередь входа экрана безвредными действиями до отказа (кадры не идут, очередь не читается).
    /// Возвращает, сколько действий легло в очередь.
    pub fn fill_screen_input_queue(&self) -> usize {
        let mut queued = 0;
        while self.sender.send_action(ScreenAction::SafDirectoryRequestNotSent) == InputDelivery::Queued {
            queued += 1;
        }
        queued
    }

    pub fn report(&self) -> ScreenReport {
        self.board.latest().expect("отчёт экрана опубликован")
    }

    /// Текущая плашка видео: номер и причина.
    pub fn banner(&self) -> Option<(u64, VideoAlert)> {
        self.source.video_banner()
    }

    // ---- Руки: действия и пальцы ------------------------------------------------------------------------------

    pub fn send(&mut self, action: ScreenAction) {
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

    pub fn tap(&mut self, point: Point) {
        self.touch(TouchPhase::Began, point);
        self.ui_frames(3);
        self.touch(TouchPhase::Ended, point);
        self.ui_frames(3);
    }

    pub fn shutter_center_pt(&self) -> Point {
        let widgets = &ScreenConfig::default().widgets;
        let layout = ScreenLayout::new(&ScreenConfig::default().layout, SURFACE).expect("раскладка");
        let shift = layout.bottom_anchor_shift_pt();
        Point::new(
            widgets.bottom.shutter_center_x_pt,
            widgets.bottom.shutter_center_y_pt + shift,
        )
    }

    pub fn tap_shutter(&mut self) {
        let shutter = self.shutter_center_pt();
        self.tap(shutter);
    }

    // ---- Сценарные шаги ---------------------------------------------------------------------------------------

    /// Вход в режим `VIDEO` и ожидание взведённого превью (запись теперь только подключит кодер).
    pub fn enter_video_mode(&mut self) {
        let arms_before = self.arm_count();
        self.send(ScreenAction::ModeSelected(CaptureMode::Video));
        self.pump_until(
            "превью видео взведено после входа в VIDEO",
            |s| s.arm_count() > arms_before,
        );
    }

    /// Сколько раз рендер получил команду взвода видеопути.
    pub fn arm_count(&self) -> usize {
        self.render.video_command_count(VideoProbeCommandKind::Arm)
    }

    /// Последняя взведённая спецификация видеопути.
    pub fn last_armed_spec(&self) -> VideoArmSpec {
        self.render
            .armed_specs
            .lock()
            .unwrap()
            .last()
            .copied()
            .expect("видеопуть взведён хотя бы раз")
    }

    /// Закрывает страницы настроек и ждёт, пока камера вернётся к жизни.
    ///
    /// Перевзвод превью под новые настройки ждать не нужно: служба исполняет накопленный взвод ПЕРВЫМ, когда
    /// приходит следующая команда (старт записи), поэтому ролик всегда пишется по свежим настройкам.
    pub fn leave_settings(&mut self) {
        let mut guard = 0;
        while self.report().state.settings_open {
            self.send(ScreenAction::SettingsBackRequested);
            guard += 1;
            assert!(guard < 8, "страницы настроек не закрываются: {:?}", self.report().state);
        }
        self.handle
            .wait_until_status(WAIT, |status| status.state.name() == "streaming")
            .expect("поток возобновлён после настроек");
        self.complete_camera_frames(2);
        self.ui_frames(4);
    }

    /// Открывает настройки видео, выполняет правки `edit`, закрывает настройки и записывает ролик по новому плану.
    pub fn change_settings_and_record(&mut self, edit: impl FnOnce(&mut Self)) -> RecordedClip {
        self.change_settings(edit);
        self.record_clip()
    }

    /// Открывает настройки видео, выполняет правки `edit` и закрывает настройки (запись не начинается).
    pub fn change_settings(&mut self, edit: impl FnOnce(&mut Self)) {
        self.open_video_settings();
        edit(self);
        self.leave_settings();
    }

    /// Нажимает затвор, ждёт открытия кодера, тап по затвору останавливает ролик и ждёт сохранения.
    ///
    /// Возвращает план, с которым запись реально началась.
    pub fn record_clip(&mut self) -> RecordedClip {
        let clip = self.start_clip();
        self.stop_clip();
        clip
    }

    /// Старт записи реальным тапом по затвору; возвращает план и ждёт подтверждения «идёт запись».
    pub fn start_clip(&mut self) -> RecordedClip {
        let opened_before = self.platform.opened_specs().len();
        let rust_outputs_before = self.recorder_bridge.rust_output_count();
        self.tap_shutter();
        self.pump_until("кодер открыт и запись идёт", |s| {
            s.platform.opened_specs().len() > opened_before && s.report().state.video_recorder_recording
        });
        assert_eq!(self.report().state.shutter_activity, ShutterActivity::Recording);
        let spec = self
            .platform
            .opened_specs()
            .last()
            .cloned()
            .expect("спецификация кодера");
        RecordedClip {
            spec,
            armed: self.last_armed_spec(),
            file: (self.recorder_bridge.rust_output_count() > rust_outputs_before)
                .then(|| self.recorder_bridge.last_rust_output())
                .flatten(),
        }
    }

    /// Остановка записи тапом по затвору и ожидание сохранённого файла в журнале ролика.
    pub fn stop_clip(&mut self) {
        let saved_before = self.journal.snapshot().0.len();
        self.tap_shutter();
        self.pump_until("ролик сохранён", |s| {
            s.journal.snapshot().0.len() > saved_before
        });
        assert_eq!(self.report().state.shutter_activity, ShutterActivity::Idle);
    }
}
