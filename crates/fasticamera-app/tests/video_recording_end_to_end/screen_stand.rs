//! Общий стенд «экран камеры + настоящая служба видеозаписи» для сквозных тестов контракта W1.
//!
//! Путь тот же, что на телефоне: палец/действие → `CameraScreenSource` → `EffectExecutor` → `VideoControlPort` →
//! поток `fasticamera-video-control` (`VideoControlService`) → `ProductVideoRecorder` → фейки платформы.
//! Служба живёт отдельно от экрана: [`ScreenStand::reinstall_screen`] ставит свежий экран к той же службе.

use std::sync::Arc;
use std::time::{Duration, Instant};

use app_config::{LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_android::BackendDiagnostics;
use camera_contract::fixtures::oneplus11_visible_cameras;
use camera_core::CameraHandle;
use camera_core::fake::FakeBackendControl;
use camera_screen::shutter::ShotRequest;
use camera_screen::{CameraScreen, ScreenAction, ScreenConfig, ScreenLayout, ScreenTouch, VideoAlert};
use fasticamera::app_settings::SettingsWiring;
use fasticamera::app_settings::engine_port::HandleEnginePort;
use fasticamera::camera_config::CameraConfig;
use fasticamera::camera_screen_capture::{CaptureService, SubmitOutcome};
use fasticamera::camera_screen_effects::{EffectExecutor, EffectTargets, HandleCameraPort};
use fasticamera::camera_screen_facts::EngineFactsSource;
use fasticamera::camera_screen_input::{InputDelivery, ScreenInputSender, screen_input_channel};
use fasticamera::camera_screen_service::SilentShutterSound;
use fasticamera::camera_screen_source::{
    CameraScreenSource, GravityLink, ScreenBoard, ScreenReport, ScreenSourceParts,
};
use fasticamera::camera_screen_video::{RecordedVideoJournal, VideoPortContext};
use fasticamera::camera_service::CameraServices;
use fasticamera::camera_wiring::{CameraBackendParts, CameraLinks, start_camera_with_links};
use fasticamera::gpu_services::RenderStatusSource;
use fasticamera::horizon_facts::HorizonFactsWatcher;
use fasticamera::look_white_stops::LookWhiteStopsWatcher;
use fasticamera::raw_stream_services::RawStreamServices;
use fasticamera::scope_labels::ScopeLabelsWatcher;
use fasticamera::still_plan_settings::StillPlanSettingsSource;
use fasticamera::video_control::{VideoControlService, VideoControlShutdown, VideoControlTiming, VideoRecorderDriver};
use fasticamera::video_recording::{ProductVideoRecorder, VideoStillPlatformServices};
use fasticamera::viewfinder_pacing_control::LocalVideoPoolDemand;
use look_contract::LookRecipe;
use settings_contract::SettingChange;
use shell_contract::clock::MonotonicNanos;
use shell_contract::saf_storage::SafStorageService;
use shell_contract::surface::SurfaceSize;
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};
use ui_core::geometry::Point;
use ui_draw::frame_source::{BackdropContinuity, UiFrameRequest, UiFrameSource};
use ui_draw::geometry::PxSize;
use ui_kit::tokens::UiKitTokens;
use video_contract::{StorageDestination, VideoDeviceLimits};

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, FakeStillPlatform, RecordingPlatformBridge};
use shell_contract::time_source::SystemTimeSource;

const SURFACE: SurfaceSize = SurfaceSize {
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

struct NoCapture;
impl CaptureService for NoCapture {
    fn submit(&self, _request: ShotRequest, _look: LookRecipe, _now: MonotonicNanos) -> SubmitOutcome {
        SubmitOutcome::Accepted
    }
}

/// Что подставить в стенд.
pub struct StandOptions {
    /// Носитель видео в настройках при старте.
    pub storage: StorageDestination,
    /// SAF-сервис для папок и USB OTG (`None` — штатный `DCIM`).
    pub saf: Option<Arc<dyn SafStorageService>>,
    /// Ритм службы (тесты сокращают перепроверку носителя).
    pub timing: VideoControlTiming,
    /// Свободное место на носителе, байт.
    pub free_bytes: u64,
    /// Служба RAW-сцены (sim-04): с ней тумблер «RAW Scene» превращает запись в сцену. `None` — сцен нет.
    pub scene_service: Option<fasticamera::scene_recording::SceneRecordingService>,
    /// Журнал «чёрный ящик» (sim-05): с ним движок, исполнитель настроек и исполнитель вида пишут записи-входы в ЭТОТ
    /// журнал, как на телефоне. `None` — журнала нет.
    pub journal: Option<fasticamera::flight_recorder::FlightRecorderLink>,
    /// Библиотека пресетов вида: с ней у исполнителя эффектов есть исполнитель вида (и его запись `look_recipe`).
    pub look: Option<fasticamera::look_service::LookHandle>,
    /// Закрепы запуска (`--metering-period` и другие): сильнее выбора человека, в файл настроек не попадают.
    pub launch_pins: app_config::LaunchPins,
}

impl Default for StandOptions {
    fn default() -> Self {
        Self {
            storage: StorageDestination::DefaultMediaStore,
            saf: None,
            timing: VideoControlTiming {
                recording_poll: Duration::from_millis(10),
                ..VideoControlTiming::default()
            },
            free_bytes: 32 * 1024 * 1024 * 1024,
            scene_service: None,
            journal: None,
            look: None,
            launch_pins: app_config::LaunchPins::default(),
        }
    }
}

pub struct ScreenStand {
    services: CameraServices,
    pub handle: CameraHandle,
    /// Фейк бэкенда камеры: по журналу вызовов тест считает перенастройки (`ConfigureSession`).
    pub control: Arc<FakeBackendControl>,
    source: Option<CameraScreenSource>,
    sender: ScreenInputSender,
    board: Arc<ScreenBoard>,
    pub store: SettingsStore,
    wiring: SettingsWiring,
    /// Журнал, к которому подключены движок и исполнители (если стенд собран с ним).
    journal_link: Option<fasticamera::flight_recorder::FlightRecorderLink>,
    look: Option<fasticamera::look_service::LookHandle>,
    pub platform: Arc<FakeShellPlatform>,
    pub render: Arc<FakeRender>,
    pub still_platform: Arc<FakeStillPlatform>,
    pub clock: Arc<FakeClock>,
    pub journal: RecordedVideoJournal,
    /// Потребность пула `RawFrameStream` глазами теста (ставит взвод превью).
    pub pool_demand: Arc<LocalVideoPoolDemand>,
    /// Сигнал автосохранения рекордера службы (как у маршрутизатора на `Paused`).
    pub interrupt: fasticamera::video_recording::VideoInterruptSignal,
    video: Option<VideoControlService>,
    ui_frame_index: i64,
}

impl ScreenStand {
    pub fn start(options: StandOptions) -> Self {
        let control = FakeBackendControl::new();
        control.set_cameras(oneplus11_visible_cameras());
        let services = start_camera_with_links(
            &CameraConfig::default(),
            CameraBackendParts {
                factory: control.factory(),
                diagnostics: Arc::new(BackendDiagnostics::new(4)),
                raw_stream: RawStreamServices::detached(),
            },
            CameraLinks {
                // Движок пишет входы человека в журнал стенда (как на телефоне); без журнала — приёмник-пустышка.
                journal: options
                    .journal
                    .as_ref()
                    .map_or_else(frame_journal::JournalSink::disabled, |link| link.sink().clone()),
                ..CameraLinks::default()
            },
            SystemTimeSource::shared(),
        );
        let handle = services.running().expect("движок запущен").handle().clone();

        let platform = Arc::new(FakeShellPlatform::new(options.free_bytes));
        let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
        let clock = Arc::new(FakeClock::new(1_000_000));
        let still_platform = Arc::new(FakeStillPlatform::new());
        let journal = RecordedVideoJournal::default();
        // Поток кадров создан с базой потока `PHOTO` плана запуска (как `provision_photo_stream_baseline` в боевой сборке):
        // взвод считает, что пул уже равен базе, и не ставит то, что с ней совпадает.
        let pool_demand = Arc::new(LocalVideoPoolDemand::new(services.video_pool_plan().photo_baseline()));

        let mut recorder = ProductVideoRecorder::new(
            Arc::new(RecordingPlatformBridge(Arc::clone(&platform))),
            Arc::clone(&platform) as Arc<dyn shell_contract::haptics::HapticsService>,
            Arc::new(SilentShutterSound::default()),
            Arc::clone(&render) as Arc<dyn fasticamera::viewfinder_control::RenderControl>,
            Arc::clone(&clock) as shell_contract::time_source::SharedTimeSource,
        )
        .with_camera(handle.clone())
        .with_video_pool_demand_control(
            Arc::clone(&pool_demand) as Arc<dyn fasticamera::viewfinder_pacing_control::VideoPoolDemandControl>
        )
        .with_render_status(Arc::clone(&render) as Arc<dyn fasticamera::gpu_services::RenderStatusSource>)
        .with_still_services(VideoStillPlatformServices {
            media_store: Arc::clone(&still_platform) as Arc<dyn shell_contract::still_media::MediaStoreService>,
            heif: Arc::clone(&still_platform) as Arc<dyn shell_contract::still_media::HeifEncoderService>,
            jpeg: Arc::clone(&still_platform) as Arc<dyn shell_contract::still_media::JpegCompressor>,
        });
        if let Some(saf) = options.saf {
            recorder = recorder.with_saf_storage(saf);
        }
        let interrupt = recorder.interrupt_signal();
        let driver = VideoRecorderDriver::new(
            recorder,
            Arc::clone(&render) as Arc<dyn fasticamera::gpu_services::RenderStatusSource>,
            VideoDeviceLimits::oneplus_cph2447(),
        )
        .with_journal(journal.clone());
        let driver = match options.scene_service {
            Some(service) => driver.with_scene_recording(service),
            None => driver,
        };

        let store = SettingsStore::open(
            std::env::temp_dir().as_path(),
            &StoreConfig {
                mode: StoreMode::InMemory,
                launch_pins: options.launch_pins,
                ..StoreConfig::default()
            },
            LegacyWhiteSource::UnavailableThisRun,
        )
        .expect("in-memory store")
        .store;
        store.apply(SettingChange::VideoStorageDestination(options.storage));
        let wiring = SettingsWiring {
            store: store.clone(),
            still_plan: StillPlanSettingsSource::default(),
            flight_recorder: options.journal.clone().unwrap_or_else(|| {
                fasticamera::flight_recorder::FlightRecorderLink::unavailable("в тесте журнал не подключён")
            }),
            scene_stream: None,
        };
        let initial = VideoPortContext {
            settings: store.snapshot().settings.video.clone(),
            ..VideoPortContext::default()
        };
        let video = VideoControlService::spawn(driver, initial, options.timing).expect("поток службы видеозаписи");

        let (sender, receiver) = screen_input_channel(128);
        let board = Arc::new(ScreenBoard::default());
        let mut stand = Self {
            services,
            handle,
            control,
            source: None,
            sender,
            board,
            store,
            wiring,
            journal_link: options.journal,
            look: options.look,
            platform,
            render,
            still_platform,
            clock,
            journal,
            pool_demand,
            interrupt,
            video: Some(video),
            ui_frame_index: 0,
        };
        stand.source = Some(stand.build_source(receiver));
        stand.sender.send_action(ScreenAction::SurfaceResized(SURFACE));
        stand.handle.enter_foreground().expect("вход на передний план");
        stand
            .handle
            .wait_until_status(WAIT, |status| status.state.name() == "streaming")
            .expect("поток пошёл");
        stand.complete_camera_frames(2);
        stand.ui_frames(4);
        stand
    }

    fn build_source(&self, receiver: fasticamera::camera_screen_input::ScreenInputReceiver) -> CameraScreenSource {
        let render_control = Arc::clone(&self.render) as Arc<dyn fasticamera::viewfinder_control::RenderControl>;
        let settings_runtime = self.wiring.runtime_for_screen(
            Box::new(HandleEnginePort::new(self.handle.clone())),
            Arc::clone(&render_control),
        );
        let video = self.video.as_ref().expect("служба видеозаписи жива");
        let executor = EffectExecutor::new(EffectTargets {
            camera: Box::new(HandleCameraPort::new(self.handle.clone())),
            haptics: Arc::clone(&self.platform) as Arc<dyn shell_contract::haptics::HapticsService>,
            commands: Arc::clone(&self.platform) as Arc<dyn shell_contract::commands::ShellCommands>,
            render: render_control,
            capture: Arc::new(NoCapture),
            shutter_sound: Arc::new(SilentShutterSound::default()),
            // Канал намерений объектива — тот же, что читает движок: переворот и зум экрана доходят до камеры.
            lens: self.services.lens_intents().clone(),
            look: self.look.clone(),
        })
        .with_settings(settings_runtime)
        .with_video(Box::new(video.attach_screen()));
        // Как в боевой сборке (`camera_screen_service`): исполнитель вида пишет `look_recipe` в тот же журнал.
        let executor = match &self.journal_link {
            Some(link) => executor.with_input_journal(link.sink().clone()),
            None => executor,
        };
        let screen = CameraScreen::new(
            ScreenConfig::default(),
            UiKitTokens::default(),
            ui_core::time::MotionPreference::Full,
        )
        .expect("экран");
        let horizon_facts = HorizonFactsWatcher::new(self.render.horizon_facts_board());
        CameraScreenSource::new(ScreenSourceParts {
            look_white_stops: LookWhiteStopsWatcher::silent(),
            scope_labels: ScopeLabelsWatcher::silent(),
            screen,
            input: receiver,
            facts: Box::new(EngineFactsSource::new(self.handle.clone())),
            look_facts: None,
            gravity: GravityLink::Unavailable {
                reason: "e2e тест".to_owned(),
            },
            executor,
            board: Arc::clone(&self.board),
            report_min_interval: Duration::ZERO,
        })
        .with_horizon_facts(horizon_facts)
    }

    /// Переустановка экрана (рендер снял экран): прежний источник уничтожен, свежий подключён к ТОЙ ЖЕ службе.
    pub fn reinstall_screen(&mut self) {
        self.drop_screen();
        self.install_screen();
    }

    /// Рендер снял экран и новый ещё не поставил: порт прежнего экрана уничтожен (служба видит «экрана нет»).
    pub fn drop_screen(&mut self) {
        self.source = None;
    }

    /// Рендер поставил свежий экран, подключённый к ТОЙ ЖЕ службе.
    pub fn install_screen(&mut self) {
        let (sender, receiver) = screen_input_channel(128);
        self.sender = sender;
        self.source = Some(self.build_source(receiver));
        self.sender.send_action(ScreenAction::SurfaceResized(SURFACE));
        self.ui_frames(4);
    }

    /// Настоящее выключение службы (как при завершении маршрутизатора).
    pub fn shutdown_video(&mut self) -> VideoControlShutdown {
        self.source = None;
        self.video.take().expect("служба видеозаписи жива").shutdown()
    }

    pub fn video_service(&self) -> &VideoControlService {
        self.video.as_ref().expect("служба видеозаписи жива")
    }

    /// Отдаёт движку `count` кадров камеры. Настоящая камера гонит кадры сама, а фейк отдаёт их по одному; кадр,
    /// отправленный в момент смены сессии (переворот, перенастройка), движок вправе отбросить как устаревший —
    /// поэтому не принятый кадр отдаётся заново, пока движок его не посчитает или не выйдет срок.
    pub fn complete_camera_frames(&self, count: u64) {
        const ACCEPT_WINDOW: Duration = Duration::from_millis(200);
        for _ in 0..count {
            let before = self.handle.status().stream.results_completed;
            let deadline = Instant::now() + WAIT;
            loop {
                self.control.complete_frames(1, FRAME_INTERVAL);
                let accepted = self
                    .handle
                    .wait_until_status(ACCEPT_WINDOW, |status| status.stream.results_completed > before)
                    .is_some();
                if accepted {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "движок не принял результат кадра за {WAIT:?}"
                );
            }
        }
    }

    /// Намерение объектива от экрана (жест зума или кнопка) тем же каналом, что читает движок.
    pub fn publish_lens_intent(&self, intent: camera_contract::zoom::LensIntent) {
        self.services.lens_intents().publish(intent);
    }

    pub fn ui_frames(&mut self, count: usize) {
        for _ in 0..count {
            self.ui_frame_index += 1;
            self.clock.advance_ms(UI_FRAME_MS as u64);
            // Поток рендера публикует факты горизонта в конце каждого кадра; фейк делает это перед кадром экрана.
            self.render.publish_horizon_board();
            let request = UiFrameRequest {
                present_time: MonotonicNanos::from_nanos(self.ui_frame_index * UI_FRAME_MS * 1_000_000),
                logical_size: PxSize::new(SURFACE.width_px as f32, SURFACE.height_px as f32),
                px_per_pt: SURFACE.width_px as f32 / SURFACE_WIDTH_PT,
                backdrop: BackdropContinuity::Live,
            };
            self.source
                .as_mut()
                .expect("экран установлен")
                .produce_frame(&request)
                .expect("кадр экрана");
        }
    }

    /// Крутит кадры, пока условие не выполнится (служба отвечает асинхронно); паникует по таймауту.
    pub fn pump_until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "не дождались: {what}; плашка: {:?}; отчёт: {:?}",
                self.banner(),
                self.report().state
            );
            self.ui_frames(1);
            std::thread::sleep(PUMP_STEP);
        }
    }

    pub fn report(&self) -> ScreenReport {
        self.board.latest().expect("отчёт экрана опубликован")
    }

    /// Текущая плашка видео: номер и причина.
    pub fn banner(&self) -> Option<(u64, VideoAlert)> {
        self.source.as_ref().and_then(CameraScreenSource::video_banner)
    }

    /// Что индикатор уровня рисует сейчас (`None` — фактов горизонта у экрана нет).
    pub fn horizon_reading(&self) -> Option<camera_screen::HorizonLevelReading> {
        self.source.as_ref()?.screen_state().video().horizon_level().reading()
    }

    /// Сколько раз экрану отправлены факты горизонта и сообщения «фактов нет» (счётчики наблюдателя).
    pub fn horizon_counters(&self) -> fasticamera::horizon_facts::HorizonFactsCounters {
        self.source.as_ref().expect("экран установлен").horizon_facts_counters()
    }

    pub fn at_now(&self) -> MonotonicNanos {
        MonotonicNanos::from_nanos(self.ui_frame_index * UI_FRAME_MS * 1_000_000)
    }

    pub fn send_action(&mut self, action: ScreenAction) {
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

    pub fn hold_and_drag(&mut self, from: Point, to: Point, hold_ms: i64) {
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

    pub fn layout(&self) -> ScreenLayout {
        ScreenLayout::new(&ScreenConfig::default().layout, SURFACE).expect("раскладка")
    }

    pub fn shutter_center_pt(&self) -> Point {
        let cfg = &ScreenConfig::default().widgets;
        let shift = self.layout().bottom_anchor_shift_pt();
        Point::new(cfg.bottom.shutter_center_x_pt, cfg.bottom.shutter_center_y_pt + shift)
    }

    pub fn pause_center_pt(&self) -> Point {
        let cfg = &ScreenConfig::default().widgets;
        let shift = self.layout().bottom_anchor_shift_pt();
        cfg.video.pause_button_rect(&cfg.bottom, shift).center()
    }

    pub fn photo_center_pt(&self) -> Point {
        let cfg = &ScreenConfig::default().widgets;
        let shift = self.layout().bottom_anchor_shift_pt();
        cfg.video.photo_button_rect(&cfg.bottom, shift).center()
    }
}
