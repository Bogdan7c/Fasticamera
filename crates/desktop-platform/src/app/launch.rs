//! Запуск настольной сборки: то, что на телефоне делает вход JNI `initialize` + Activity, — папки, конфиг,
//! журнал, части платформы ПК — и сборка ТОЙ ЖЕ функцией `assemble_app`, что на телефоне (E147, E155).
//!
//! Запуск не ставит одиночек процесса (подписчик логов, перехватчик паник): это решает тот, кто владеет
//! процессом (инструмент `tools/desktop`). Поэтому в одном тестовом процессе можно собрать несколько приложений.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use fasticamera::app_assembly::{AppLaunch, AssembledApp, PerformanceHintSupport, PlatformParts, assemble_app};
use fasticamera::app_directory::AppDirectory;
use fasticamera::event_router::LogcatScenarioOutput;
use fasticamera::flight_recorder::{FlightRecorder, RecorderIdentity};
use shell_contract::event_queue::{ShellQueueConfig, shell_event_channel};

use super::camera::DesktopCameraPlatform;
use super::config::{DesktopConfigError, load_desktop_config};
use super::control::{ControlParts, DesktopControl};
use super::display::{DesktopDisplayPlatform, DesktopSurfaceKind, SnapshotPortSlot};
use super::prompts::PromptBoard;
use super::shell::DesktopShellPlatform;
use super::system_clock::SystemMonotonicClock;
use crate::clock::MonotonicClock;
use crate::event_link::EventLink;
use crate::run_journal::{JournalError, RunJournal};
use crate::screen_profile::{PhoneScreenProfile, ScreenProfileError};
use crate::storage::{DataRoot, DesktopDirectories, StorageError};
use crate::stubs::commands::{PermissionPolicy, PermissionPolicyHandle};
use crate::stubs::diagnostics::DesktopDiagnostics;
use crate::stubs::performance_hint::DesktopPerformanceHints;
use crate::stubs::refusal::{CommandRefusals, PlatformFailureCounter};
use crate::text_input::text_input_channel;
use crate::vsync::{DesktopVsync, RefreshRate, VsyncConfig, VsyncMode};

/// С чем запускается настольная сборка.
#[derive(Debug, Clone)]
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
    /// Папка приложения отвергнута.
    #[error("папка приложения {path}: {reason}")]
    AppDirectory {
        /// Путь.
        path: String,
        /// Причина.
        reason: String,
    },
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
    /// Причина, по которой видеокарта не поднялась (`None` — поднялась или показ ещё не открыт).
    gpu_failure: Arc<Mutex<Option<String>>>,
    app: Option<AssembledApp>,
    /// Владелец жизни «чёрного ящика»: без него журнал перестанет писать.
    _flight_recorder: FlightRecorder,
}

impl DesktopApp {
    /// Почему видеокарта не поднялась.
    pub fn gpu_failure(&self) -> Option<String> {
        self.gpu_failure.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Останавливает приложение, как закрытие Activity: очередь событий закрывается, маршрутизатор дочитывает её
    /// и отпускает рендер, камеру и экран. Экран убирать до этого (`DesktopControl::withdraw_screen`).
    pub fn shut_down(mut self, timeout: Duration) -> Result<(), DesktopShutdownError> {
        self.control.close_events();
        let Some(app) = self.app.take() else { return Ok(()) };
        // Ожидание на своём потоке: зависший маршрутизатор не должен повесить вызывающего навсегда.
        let (done_sender, done_receiver) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            // Вызывающий мог уйти по сроку: тогда итог никому не нужен.
            let _caller_gone = done_sender.send(app.wait_for_router_exit());
        });
        match done_receiver.recv_timeout(timeout) {
            Ok(Ok(())) => {
                if waiter.join().is_err() {
                    return Err(DesktopShutdownError::RouterLost("поток ожидания упал".to_owned()));
                }
                Ok(())
            }
            Ok(Err(lost)) => Err(DesktopShutdownError::RouterLost(lost.to_string())),
            Err(_timeout) => Err(DesktopShutdownError::RouterTimeout(timeout)),
        }
    }
}

/// Собирает и запускает настольную сборку. Экрана ещё нет: его показывает окно (`DesktopControl::show_screen`).
pub fn launch_desktop_app(options: &DesktopLaunchOptions) -> Result<DesktopApp, DesktopLaunchError> {
    let directories = DesktopDirectories::prepare(&options.data_root)?;
    let run_dir = directories.create_run_dir()?;
    let clock: Arc<dyn MonotonicClock> = Arc::new(SystemMonotonicClock::default());
    let journal = RunJournal::open(&run_dir, Arc::clone(&clock))?;
    let config = load_desktop_config(&options.config_path, &directories.journals_dir)?;
    let profile = PhoneScreenProfile::load(&options.screen_profile_path)?;
    let app_directory = app_directory(&directories.app_dir)?;
    // «Чёрный ящик» создаётся так же, как на телефоне при `initialize`: по секции конфига, с подписью устройства.
    let flight_recorder = FlightRecorder::start(
        config.runtime.flight_recorder(),
        RecorderIdentity::from_config(&config.runtime),
    );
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
        Arc::clone(&clock),
    ));
    let (text_input, text_tool) = text_input_channel(journal.clone(), events.clone());
    let snapshots = SnapshotPortSlot::default();
    let display = DesktopDisplayPlatform::new(options.surface, snapshots.clone());
    let gpu_failure = display.gpu_failure_slot();
    let parts = PlatformParts {
        shell: Box::new(DesktopShellPlatform {
            events: events_receiver,
            refusals,
            permission: permission.clone(),
            vsync: Arc::clone(&vsync),
            text_input: Arc::new(text_input),
            diagnostics: Arc::new(DesktopDiagnostics::new(events.clone(), failures)),
            photos_dir: directories.photos_dir.clone(),
        }),
        display: Box::new(display),
        camera: Box::new(DesktopCameraPlatform::new(journal.clone())),
        performance_hints: PerformanceHintSupport::Platform(Arc::new(DesktopPerformanceHints::new(journal.clone()))),
        // Строки сценариев — в журнал процесса (на ПК подписчик пишет в stderr), как на телефоне в logcat.
        scenario_output: Box::new(LogcatScenarioOutput::default()),
    };
    let app = assemble_app(
        AppLaunch {
            config: &config.runtime,
            launch_config_text: Some(&config.text),
            app_directory: &app_directory,
            flight_recorder: flight_recorder.link().clone(),
        },
        parts,
    )
    .map_err(|error| DesktopLaunchError::Assembly(error.to_string()))?;
    let control = Arc::new(DesktopControl::new(ControlParts {
        events,
        profile,
        clock,
        permission,
        snapshots,
        text_answers: text_tool.answers,
        vsync: vsync.feed(),
    }));
    Ok(DesktopApp {
        control,
        prompts: PromptBoard::new(text_tool.prompts),
        directories,
        run_dir,
        journal,
        gpu_failure,
        app: Some(app),
        _flight_recorder: flight_recorder,
    })
}

/// Окно — такт от композитора с запасным метрономом; без экрана — только метроном (E152).
fn vsync_mode(surface: DesktopSurfaceKind) -> VsyncMode {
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
