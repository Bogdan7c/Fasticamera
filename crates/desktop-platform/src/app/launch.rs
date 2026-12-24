//! Запуск настольной сборки: то, что на телефоне делает вход JNI `initialize` + Activity, — папки, конфиг,
//! журнал, части платформы ПК — и сборка ТОЙ ЖЕ функцией `assemble_app`, что на телефоне (E147, E155).
//!
//! С источником кадров (`sim-08`) приложение получает его камеру, датчики, нагрев и звук, устройство и настройки
//! материала ([`super::source_settings`]). Что это за источник, запуск не знает: только [`CameraSource`].
//!
//! Запуск не ставит одиночек процесса (подписчик логов, перехватчик паник): это решает тот, кто владеет
//! процессом (инструмент `tools/desktop`). Поэтому в одном тестовом процессе можно собрать несколько приложений.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use camera_core::white::{ContinuedWhite, WhiteFollowPacing, WhiteStart};
use camera_source::{
    CameraSource, Notice, NoticeBoard, NoticeKey, NoticeKind, PlaybackTransport, SourceServices, StreamHistory,
};
use fasticamera::app_assembly::{AppLaunch, PerformanceHintSupport, PlatformParts, assemble_app};
use fasticamera::app_directory::AppDirectory;
use fasticamera::flight_recorder::{FlightRecorder, RecorderIdentity, SimulatorRun};
use fasticamera::scene_replay::{HumanActionPort, RunDirector};
use gpu_vulkan::swapchain::DisplayColorReport;
use render_loop::reference_frames::SharedReferenceExchange;
use render_loop::viewfinder::white_replay::WhiteReplay;
use render_loop::vulkan_backend::SharedFrameSumSink;
use shell_contract::answer_schedule::PhoneTempoPorts;
use shell_contract::event_queue::{ShellQueueConfig, shell_event_channel};
use shell_contract::time_source::SystemTimeSource;
use shell_contract::turns;

use super::agent_hooks::AgentHooks;
use super::camera::{DesktopCameraFeed, DesktopCameraPlatform};
use super::config::{ConfigOverrides, DesktopConfigError, SourceExposure, load_desktop_config};
use super::control::{ControlParts, DesktopControl};
use super::display::{DesktopDisplayPlatform, DesktopFrameImport, DesktopSurfaceKind, SnapshotPortSlot};
use super::frame_memory::{FrameRegistry, GpuContextSlot, GpuFrameMemory};
use super::prompts::PromptBoard;
use super::scenarios::{DesktopScenarioOutput, ScenarioRecord, ScenarioRunner, SharedApp};
use super::shell::DesktopShellPlatform;
use super::source_events::DesktopSourceEvents;
use super::source_settings::{SourceProfile, SourceSettingsError, prepare_source_profile};
use crate::event_link::EventLink;
use crate::recorder::{
    DesktopRecorderConfig, DesktopVideoRecorder, FreeSpace, RecorderConfigError, RecorderDirectories, RecordingLog,
};
use crate::run_journal::{JournalError, RunJournal, StubOutcome, StubService};
use crate::screen_profile::{PhoneScreenProfile, ScreenProfileError};
use crate::storage::{DataRoot, DesktopDirectories, StorageError};
use crate::stubs::commands::{PermissionPolicy, PermissionPolicyHandle};
use crate::stubs::diagnostics::DesktopDiagnostics;
use crate::stubs::performance_hint::DesktopPerformanceHints;
use crate::stubs::refusal::{CommandRefusals, PlatformFailureCounter};
use crate::text_input::text_input_channel;
use crate::vsync::{DesktopVsync, RefreshRate, StepTicks, VsyncConfig, VsyncMode};

/// Ревизия настольной сборки для заголовка «чёрного ящика» (`build.rs`).
pub const BUILD_REVISION: &str = env!("FASTICAMERA_DESKTOP_REVISION");

/// С чем запускается настольная сборка.
#[derive(Clone)]
pub struct DesktopLaunchOptions {
    /// Где лежат данные настольной сборки (E158).
    pub data_root: DataRoot,
    /// Основа конфига запуска (`crates/desktop-platform/config/desktop.json` или своя).
    pub config_path: PathBuf,
    /// Профиль экрана телефона (`device-profiles/<телефон>/screen.json`).
    pub screen_profile_path: PathBuf,
    /// Окно или «без экрана».
    pub surface: DesktopSurfaceKind,
    /// Частота монитора (для такта экрана).
    pub refresh_rate: RefreshRate,
    /// Источник кадров; `None` — камеры нет.
    pub source: Option<Arc<dyn CameraSource>>,
    /// Кому отдавать суммы кадров экрана и записи; `None` — не считать (копия каждого кадра стоит времени).
    pub frame_sums: Option<SharedFrameSumSink>,
    /// Темп «как на телефоне» пошагового прогона (E51): расписания, выданные источником; `None` — прогон идёт «ровно».
    pub phone_tempo: Option<PhoneTempoPorts>,
    /// В каком цветовом пространстве приложение считает картинку экрана: как сказала поверхность или как у телефона,
    /// снявшего сцену (sim-11). В окне заданное не применяется — монитор показал бы P3 как sRGB, — а остаётся
    /// пометкой прогона.
    pub color_report: DisplayColorReport,
    /// Сколько места под запись видит приложение.
    pub free_space: FreeSpace,
    /// Настройки кодера записи (`crates/desktop-platform/config/recorder.json` или свои).
    pub recorder: DesktopRecorderConfig,
}

impl std::fmt::Debug for DesktopLaunchOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DesktopLaunchOptions")
            .field("data_root", &self.data_root)
            .field("config_path", &self.config_path)
            .field("screen_profile_path", &self.screen_profile_path)
            .field("surface", &self.surface)
            .field("refresh_rate", &self.refresh_rate)
            .field("source", &self.source.as_ref().map(|source| source.describe()))
            .field("phone_tempo", &self.phone_tempo)
            .field("color_report", &self.color_report)
            .field("recorder", &self.recorder)
            .finish()
    }
}

/// Почему запуск не удался.
#[derive(Debug, thiserror::Error)]
pub enum DesktopLaunchError {
    /// Папки данных не готовы.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// Журнал прогона не открылся.
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// Конфиг запуска не собрался.
    #[error(transparent)]
    Config(#[from] DesktopConfigError),
    /// Профиль экрана телефона не читается.
    #[error(transparent)]
    ScreenProfile(#[from] ScreenProfileError),
    /// Настройки кодера записи противоречат друг другу.
    #[error(transparent)]
    Recorder(#[from] RecorderConfigError),
    /// Папка приложения отвергнута.
    #[error("папка приложения {path}: {reason}")]
    AppDirectory {
        /// Путь.
        path: String,
        /// Причина.
        reason: String,
    },
    /// Настройки материала не записались в свои файлы.
    #[error(transparent)]
    SourceSettings(#[from] SourceSettingsError),
    /// Очередь событий не создалась.
    #[error("очередь событий оболочки: {0}")]
    EventQueue(String),
    /// Общая сборка отказала.
    #[error("сборка приложения: {0}")]
    Assembly(String),
}

/// Остановка не прошла штатно.
#[derive(Debug, thiserror::Error)]
pub enum DesktopShutdownError {
    /// Маршрутизатор не вернулся.
    #[error("маршрутизатор приложения не вернулся штатно: {0}")]
    RouterLost(String),
    /// Маршрутизатор не кончился за срок.
    #[error("маршрутизатор приложения не кончился за {0:?}")]
    RouterTimeout(Duration),
}

/// Собранное и запущенное приложение настольной сборки.
pub struct DesktopApp {
    /// Управление: окно, мышь, клавиши, снимок. Общее для окна и агента.
    pub control: Arc<DesktopControl>,
    /// Открытое окно ввода текста (имя пресета, числа настроек): его видят окно инструмента и агент.
    pub prompts: PromptBoard,
    /// Папки данных настольной сборки.
    pub directories: DesktopDirectories,
    /// Папка этого прогона (журнал заглушек, снимки агента).
    pub run_dir: PathBuf,
    /// Журнал прогона.
    pub journal: RunJournal,
    /// Видеокарта показа.
    gpu: GpuContextSlot,
    /// Приложение; сценарии агента берут его отсюда.
    app: SharedApp,
    scenarios: ScenarioRunner,
    source: Option<Arc<dyn CameraSource>>,
    /// Доска пометок источника (без источника — своя: туда пишут службы ПК).
    notices: NoticeBoard,
    recordings: RecordingLog,
    step_ticks: StepTicks,
    human_actions: HumanActionPort,
    run_director: RunDirector,
    /// Обмен с рендером о кадрах-эталонах (FR124): прогон называет им кадры сцены тем же кодом, что телефон.
    reference_frames: SharedReferenceExchange,
    /// Владелец жизни «чёрного ящика»: без него журнал перестанет писать.
    _flight_recorder: FlightRecorder,
}

impl DesktopApp {
    /// Почему видеокарта не поднялась.
    pub fn gpu_failure(&self) -> Option<String> {
        self.gpu.failure()
    }

    /// Источник кадров этого запуска.
    pub fn source(&self) -> Option<&Arc<dyn CameraSource>> {
        self.source.as_ref()
    }

    /// Доска пометок: чего источник и службы ПК не исполнили.
    pub fn notices(&self) -> NoticeBoard {
        self.notices.clone()
    }

    /// Управление воспроизведением; `None` — источника нет или он живой.
    pub fn transport(&self) -> Option<Arc<dyn PlaybackTransport>> {
        self.source.as_ref().and_then(|source| source.transport())
    }

    /// Отчёты приёмника записи.
    pub fn recordings(&self) -> RecordingLog {
        self.recordings.clone()
    }

    /// Такт экрана для пошагового водителя: рабочий, только если приложение собрано его поручением.
    pub fn step_ticks(&self) -> StepTicks {
        self.step_ticks.clone()
    }

    /// Вход, которым повторяются записанные действия человека.
    pub fn human_actions(&self) -> HumanActionPort {
        self.human_actions.clone()
    }

    /// Обмен о кадрах-эталонах: чем прогон называет кадры, готовую картинку которых надо снять.
    pub fn reference_frames(&self) -> SharedReferenceExchange {
        Arc::clone(&self.reference_frames)
    }

    /// Режим, запись и журнал прогона.
    pub fn run_director(&self) -> RunDirector {
        self.run_director.clone()
    }

    /// Всё, что нужно сеансу агента сверх мыши и снимка.
    pub fn agent_hooks(&self) -> AgentHooks {
        AgentHooks {
            notices: self.notices.clone(),
            transport: self.transport(),
            scenarios: self.scenarios.clone(),
        }
    }

    /// Останавливает приложение, как закрытие Activity: очередь событий закрывается, маршрутизатор дочитывает её
    /// и отпускает рендер, камеру и экран. Экран убирать до этого (`DesktopControl::withdraw_screen`).
    pub fn shut_down(self, timeout: Duration) -> Result<(), DesktopShutdownError> {
        for notice in self.notices.snapshot() {
            record_notice(&self.journal, "notice_at_exit", &notice);
        }
        self.control.close_events();
        let Some(app) = self.app.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return Ok(());
        };
        // Ожидание на своём потоке: зависший маршрутизатор не должен повесить вызывающего навсегда.
        let (done_sender, done_receiver) = mpsc::channel();
        let waiter = turns::spawn(
            std::thread::Builder::new().name("desktop-shutdown".to_owned()),
            move || {
                // Вызывающий мог уйти по сроку: тогда итог никому не нужен.
                let _caller_gone = done_sender.send(app.wait_for_router_exit());
            },
        )
        .map_err(|error| DesktopShutdownError::RouterLost(format!("поток ожидания не создан: {error}")))?;
        match turns::recv_timeout(&done_receiver, timeout) {
            Ok(Ok(())) => {
                if turns::join(waiter).is_err() {
                    return Err(DesktopShutdownError::RouterLost("поток ожидания упал".to_owned()));
                }
                Ok(())
            }
            Ok(Err(lost)) => Err(DesktopShutdownError::RouterLost(lost.to_string())),
            Err(_timeout) => Err(DesktopShutdownError::RouterTimeout(timeout)),
        }
    }
}

/// Собирает и запускает настольную сборку в новой папке прогона. Экрана ещё нет: его показывает окно
/// (`DesktopControl::show_screen`).
pub fn launch_desktop_app(options: &DesktopLaunchOptions) -> Result<DesktopApp, DesktopLaunchError> {
    let run_dir = DesktopDirectories::prepare(&options.data_root)?.create_run_dir()?;
    launch_desktop_app_in(options, run_dir)
}

/// [`launch_desktop_app`] в готовой папке прогона `run_dir`: она нужна тому, кто создаёт источник кадров ДО запуска
/// и кладёт туда его журнал. Папку заводит [`DesktopDirectories::create_run_dir`] над тем же `data_root`.
pub fn launch_desktop_app_in(
    options: &DesktopLaunchOptions,
    run_dir: PathBuf,
) -> Result<DesktopApp, DesktopLaunchError> {
    let directories = DesktopDirectories::prepare(&options.data_root)?;
    let source = options.source.clone();
    // Часы приложения — часы источника (на них стоят метки его кадров и датчиков); без источника — настоящие.
    let time = source
        .as_ref()
        .map_or_else(SystemTimeSource::shared, |source| source.time());
    let journal = RunJournal::open(&run_dir, Arc::clone(&time))?;
    let notices = source.as_ref().map(|source| source.notices()).unwrap_or_default();
    let mut profile = source_profile(options, &directories, source.as_deref(), &journal)?;
    // Перематываемый источник — запись: её экспозиция уже в кадрах.
    if source.as_ref().is_some_and(|source| source.transport().is_some()) {
        profile.overrides.exposure = SourceExposure::Recorded;
    }
    for notice in &profile.notices {
        record_notice(&journal, "notice", notice);
        notices.raise(notice.clone());
    }
    let (color_report, color_notice) = surface_color_report(options.surface, options.color_report);
    if let Some(notice) = color_notice {
        record_notice(&journal, "notice", &notice);
        notices.raise(notice);
    }
    let config = load_desktop_config(&options.config_path, &directories.journals_dir, &profile.overrides)?;
    let screen = PhoneScreenProfile::load(&options.screen_profile_path)?;
    let app_directory = app_directory(&directories.app_dir)?;
    // «Чёрный ящик» создаётся так же, как на телефоне при `initialize`: по секции конфига, с подписью устройства.
    let mut identity = RecorderIdentity::from_config(&config.runtime);
    identity.build_revision.get_or_insert_with(|| BUILD_REVISION.to_owned());
    identity.simulator = source.as_ref().map(|source| {
        let description = source.describe();
        SimulatorRun {
            source: description.kind.to_owned(),
            scene: description.title,
            details: description.details,
        }
    });
    let flight_recorder = FlightRecorder::start(config.runtime.flight_recorder(), identity);
    let (events_sender, events_receiver) = shell_event_channel(ShellQueueConfig::default())
        .map_err(|error| DesktopLaunchError::EventQueue(error.to_string()))?;
    // Единственный отправитель очереди живёт в связи: её отзыв при остановке закрывает очередь для всех.
    let events = EventLink::new(events_sender);
    let failures = PlatformFailureCounter::new();
    let refusals = CommandRefusals::new(journal.clone(), events.clone(), failures.clone());
    let permission = PermissionPolicyHandle::new(PermissionPolicy::Granted);
    let vsync = Arc::new(DesktopVsync::new(
        VsyncConfig {
            refresh_rate: options.refresh_rate,
            mode: vsync_mode(options.surface),
        },
        Arc::clone(&time),
    ));
    let (text_input, text_tool) = text_input_channel(journal.clone(), events.clone());
    let services = source.as_ref().map(|source| source.services()).unwrap_or_default();
    options.recorder.validate()?;
    let video_recorder = Arc::new(
        video_recorder(
            &refusals,
            &notices,
            &services,
            &directories,
            options.free_space,
            options.recorder.clone(),
        )
        .with_packet_journal(flight_recorder.link().sink().clone(), Arc::clone(&time)),
    );
    let recordings = video_recorder.recording_log();
    let gpu = GpuContextSlot::default();
    let (white_start, white_replay) = white_of(source.as_deref(), options.phone_tempo.as_ref());
    let (camera_feed, frame_import) = camera_of(source.clone(), &gpu, white_start);
    let snapshots = SnapshotPortSlot::default();
    let display = DesktopDisplayPlatform::new(options.surface, snapshots.clone(), gpu.clone(), frame_import)
        .with_frame_sums(options.frame_sums.clone())
        .with_answer_schedule(options.phone_tempo.as_ref().map(|ports| Arc::clone(&ports.answers)))
        .with_white_replay(white_replay)
        .with_material_start(source.as_deref().and_then(CameraSource::material_start))
        .with_color_report(color_report);
    let scenario_record = Arc::new(ScenarioRecord::default());
    let thermal = services.thermal.clone();
    let parts = PlatformParts {
        shell: Box::new(DesktopShellPlatform {
            events: events_receiver,
            refusals,
            permission: permission.clone(),
            vsync: Arc::clone(&vsync),
            text_input: Arc::new(text_input),
            diagnostics: Arc::new(DesktopDiagnostics::new(events.clone(), failures)),
            photos_dir: directories.photos_dir.clone(),
            video_recorder,
            source_services: services,
            still: config.still.clone(),
            notices: notices.clone(),
            time: Arc::clone(&time),
        }),
        display: Box::new(display),
        camera: Box::new(DesktopCameraPlatform::new(journal.clone(), camera_feed)),
        performance_hints: PerformanceHintSupport::Platform(Arc::new(DesktopPerformanceHints::new(journal.clone()))),
        // Строки сценариев — в журнал процесса (на ПК подписчик пишет в stderr) и агенту.
        scenario_output: Box::new(DesktopScenarioOutput::new(Arc::clone(&scenario_record))),
        // Те же часы — движку, рендеру, потоку кадров, записи и «чёрному ящику».
        time: Arc::clone(&time),
    };
    let app = assemble_app(
        AppLaunch {
            config: &config.runtime,
            launch_config_text: Some(&config.text),
            app_directory: &app_directory,
            flight_recorder: flight_recorder.link().clone(),
            look: profile.look,
        },
        parts,
    )
    .map_err(|error| DesktopLaunchError::Assembly(error.to_string()))?;
    // События материала — после сборки: теперь их есть кому принять.
    if let Some(source) = &source {
        source.start_events(Arc::new(DesktopSourceEvents::new(
            events.clone(),
            thermal,
            journal.clone(),
        )));
    }
    let control = Arc::new(DesktopControl::new(ControlParts {
        events,
        profile: screen,
        time,
        permission,
        snapshots,
        text_answers: text_tool.answers,
        vsync: vsync.feed(),
    }));
    let (human_actions, run_director) = (app.human_actions(), app.run_director());
    let reference_frames = app.reference_frames();
    let app: SharedApp = Arc::new(Mutex::new(Some(app)));
    Ok(DesktopApp {
        control,
        prompts: PromptBoard::new(text_tool.prompts),
        directories,
        run_dir,
        journal,
        gpu,
        scenarios: ScenarioRunner::new(Arc::clone(&app), scenario_record),
        app,
        source,
        notices,
        recordings,
        step_ticks: vsync.step_ticks(),
        human_actions,
        run_director,
        reference_frames,
        _flight_recorder: flight_recorder,
    })
}

/// Устройство и настройки материала: что переопределить в запуске. Заодно журнал прогона узнаёт, что за источник.
fn source_profile(
    options: &DesktopLaunchOptions,
    directories: &DesktopDirectories,
    source: Option<&dyn CameraSource>,
    journal: &RunJournal,
) -> Result<SourceProfile, DesktopLaunchError> {
    let Some(source) = source else {
        return Ok(SourceProfile::default());
    };
    let description = source.describe();
    journal.record(
        StubService::Source,
        "describe",
        &format!(
            "{} {}: {}",
            description.kind,
            description.title,
            description.details.join("; ")
        ),
        StubOutcome::Done,
    );
    // Настройки ПК читаются по конфигу БЕЗ переопределений: с ними сравнивается материал.
    let pc = load_desktop_config(
        &options.config_path,
        &directories.journals_dir,
        &ConfigOverrides::default(),
    )?;
    Ok(prepare_source_profile(
        &pc.runtime,
        &directories.app_dir,
        source.device(),
        source.settings().as_ref(),
    )?)
}

/// Чем начинается белая у камеры этого источника и что об этом знать рендеру. Уже шедшая камера (запись) белую не
/// открывает, а продолжает; в темпе телефона движок ещё и спрашивает сразу, а когда вопрос увидеть, решает рендер.
fn white_of(
    source: Option<&dyn CameraSource>,
    phone_tempo: Option<&PhoneTempoPorts>,
) -> (WhiteStart, Option<WhiteReplay>) {
    match source.map(CameraSource::stream_history) {
        None | Some(StreamHistory::JustOpened) => (WhiteStart::AppLaunch, None),
        Some(StreamHistory::AlreadyRunning { white_transition }) => {
            let pacing = if phone_tempo.is_some() {
                WhiteFollowPacing::AsSoonAsAnswered
            } else {
                WhiteFollowPacing::ByInterval
            };
            let schedule = phone_tempo.map(|ports| Arc::clone(&ports.white));
            let continued = ContinuedWhite {
                pacing,
                transition: white_transition,
            };
            (WhiteStart::ContinuesScene(continued), Some(WhiteReplay { schedule }))
        }
    }
}

/// Камера и чтение её кадров: от источника или «камеры нет».
fn camera_of(
    source: Option<Arc<dyn CameraSource>>,
    gpu: &GpuContextSlot,
    white_start: WhiteStart,
) -> (DesktopCameraFeed, DesktopFrameImport) {
    let Some(source) = source else {
        return (DesktopCameraFeed::Absent, DesktopFrameImport::NoCamera);
    };
    let registry = FrameRegistry::default();
    let memory = Arc::new(GpuFrameMemory::new(gpu.clone(), registry.clone()));
    (
        DesktopCameraFeed::Source {
            source,
            memory,
            white_start,
        },
        DesktopFrameImport::Frames(registry),
    )
}

/// Служба записи: ролики — в папку снимков, пометки — на доску источника, микрофон — только если звук даёт источник.
fn video_recorder(
    refusals: &CommandRefusals,
    notices: &NoticeBoard,
    services: &SourceServices,
    directories: &DesktopDirectories,
    free_space: FreeSpace,
    config: DesktopRecorderConfig,
) -> DesktopVideoRecorder {
    let recorder = DesktopVideoRecorder::new(
        refusals.clone(),
        config,
        RecorderDirectories {
            media: directories.photos_dir.clone(),
            private: directories.app_dir.clone(),
        },
    )
    .with_notices(notices.clone())
    .with_free_space(free_space);
    match services.audio {
        Some(_) => recorder.with_microphone(),
        None => recorder,
    }
}

/// Что называть приложению цветом экрана на поверхности `surface` и пометка, если заданное не применено.
fn surface_color_report(
    surface: DesktopSurfaceKind,
    wanted: DisplayColorReport,
) -> (DisplayColorReport, Option<Notice>) {
    match (surface, wanted) {
        (DesktopSurfaceKind::WaylandWindow, DisplayColorReport::Declared(declared)) => (
            DisplayColorReport::AsSurface,
            Some(Notice {
                key: NoticeKey::new("screen_color"),
                kind: NoticeKind::Mismatch,
                text: format!(
                    "сцена считалась в цвете экрана {declared:?}; в окне приложение считает в цвете окна — с телефоном \
                     цвет не сравнивать"
                ),
            }),
        ),
        (DesktopSurfaceKind::WaylandWindow | DesktopSurfaceKind::Headless, wanted) => (wanted, None),
    }
}

/// Пометка строкой журнала прогона.
fn record_notice(journal: &RunJournal, call: &str, notice: &Notice) {
    journal.record(
        StubService::Source,
        call,
        &format!("[{}] {}: {}", notice.kind.name(), notice.key.as_str(), notice.text),
        StubOutcome::Done,
    );
}

/// Окно — такт от композитора с запасным метрономом; без экрана — только метроном (E152). Приложение, которое
/// собирают поручением пошагового водителя, получает тики от него ([`DesktopApp::step_ticks`]).
fn vsync_mode(surface: DesktopSurfaceKind) -> VsyncMode {
    if turns::driven_by_steps() {
        return VsyncMode::SteppedByDriver;
    }
    match surface {
        DesktopSurfaceKind::WaylandWindow => VsyncMode::CompositorWithFallback,
        DesktopSurfaceKind::Headless => VsyncMode::MetronomeOnly,
    }
}

fn app_directory(path: &Path) -> Result<AppDirectory, DesktopLaunchError> {
    AppDirectory::new(path.to_string_lossy().into_owned()).map_err(|error| DesktopLaunchError::AppDirectory {
        path: path.display().to_string(),
        reason: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_keeps_its_own_color_and_says_so_while_a_headless_run_takes_the_scene_color() {
        let p3 = DisplayColorReport::Declared(gpu_vulkan::swapchain::DisplayColorSpace::DisplayP3);
        assert_eq!(surface_color_report(DesktopSurfaceKind::Headless, p3), (p3, None));
        let (report, notice) = surface_color_report(DesktopSurfaceKind::WaylandWindow, p3);
        assert_eq!(report, DisplayColorReport::AsSurface);
        assert!(notice.is_some_and(|notice| notice.text.contains("DisplayP3")));
        assert_eq!(
            surface_color_report(DesktopSurfaceKind::WaylandWindow, DisplayColorReport::AsSurface),
            (DisplayColorReport::AsSurface, None),
            "без записи цвета и пометки нет"
        );
    }
}
