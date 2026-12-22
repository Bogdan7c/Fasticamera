//! Исполнение строки сокета над запущенным приложением.
//!
//! Исполнитель связывает три вещи: сеанс агента приложения (`AgentSession`: мышь, клавиши, снимок, журнал),
//! хранилище снимков (PNG пишет инструмент) и оболочку (окно: размер; выход). Он не знает ни сокета, ни окна:
//! сокет приносит строку, окно — через [`WindowControl`], завершение — через [`QuitSignal`].

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use desktop_platform::agent::command::AgentCommand;
use desktop_platform::agent::session::{AgentReply, AgentSession};
use replay_camera::device::VirtualDevicePlan;
use serde_json::{Value, json};

use super::protocol::{
    JournalSummary, Reply, ScreenOutcome, ScreenSide, TransportCommand, WindowSizeRequest, parse_transport_line,
};
use super::server::LineHandler;
use super::snapshots::SnapshotStore;
use crate::host::{AppHost, Session};
use crate::simulator::library::scan_scenes;
use crate::simulator::plan::resolve_scene;

/// Почему окну не удалось выполнить команду.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WindowControlError {
    /// Окна нет: инструмент запущен без окна.
    #[error("окна нет: сборка запущена с --headless")]
    NotInWindowMode,
    /// Окно ещё не создано или уже закрыто.
    #[error("окно экрана телефона сейчас недоступно (ещё не создано или закрыто)")]
    WindowNotReady,
    /// Цикл событий окна не ответил вовремя.
    #[error("цикл событий окна не ответил на запрос за отведённое время")]
    NoAnswer,
    /// Приложение или рендер не выполнили уход в фон или возврат.
    #[error("экран не переключён: {0}")]
    ScreenRefused(String),
}

/// Управление окном для команд сокета. Режим без окна подставляет [`NoWindow`].
pub trait WindowControl: Send + Sync {
    /// Просит окно экрана телефона принять размер (физические пиксели): окно подгоняет его под пропорции телефона
    /// (FR114) и отвечает РЕАЛЬНЫМ размером, который получилось применить. Возвращается, когда цикл событий окна
    /// запрос принял.
    fn resize_window(&self, request: WindowSizeRequest) -> Result<WindowSizeRequest, WindowControlError>;

    /// Уводит приложение в фон или возвращает на передний план (экран убирается с поверхности окна или
    /// показывается на ней). Повтор — не ошибка: ответ говорит, что экран уже на нужной стороне.
    fn move_screen(&self, side: ScreenSide) -> Result<ScreenOutcome, WindowControlError>;
}

/// Окна нет (режим без окна): любая оконная команда отвечает отказом с причиной.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoWindow;

impl WindowControl for NoWindow {
    fn resize_window(&self, _request: WindowSizeRequest) -> Result<WindowSizeRequest, WindowControlError> {
        Err(WindowControlError::NotInWindowMode)
    }

    fn move_screen(&self, _side: ScreenSide) -> Result<ScreenOutcome, WindowControlError> {
        Err(WindowControlError::NotInWindowMode)
    }
}

/// Сигнал «агент попросил выйти» (`quit`). Клонируется: сокет ставит, оболочка ждёт или опрашивает.
#[derive(Debug, Clone, Default)]
pub struct QuitSignal {
    requested: Arc<(Mutex<bool>, Condvar)>,
}

impl QuitSignal {
    /// Новый сигнал (не поднят).
    pub fn new() -> Self {
        Self::default()
    }

    /// Поднимает сигнал и будит ждущих.
    pub fn request(&self) {
        let (flag, wake) = &*self.requested;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
    }

    /// Поднят ли сигнал.
    pub fn is_requested(&self) -> bool {
        *self.requested.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Блокирует поток до подъёма сигнала (режим без окна живёт в этом ожидании).
    pub fn wait(&self) {
        let (flag, wake) = &*self.requested;
        let mut raised = flag.lock().unwrap_or_else(PoisonError::into_inner);
        while !*raised {
            raised = wake.wait(raised).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Исполнитель строк сокета.
pub struct CommandExecutor {
    host: Arc<AppHost>,
    snapshots: SnapshotStore,
    windowing: Arc<dyn WindowControl>,
    quit: QuitSignal,
}

impl CommandExecutor {
    /// Исполнитель над запущенным приложением.
    pub fn new(host: Arc<AppHost>, windowing: Arc<dyn WindowControl>, quit: QuitSignal) -> Self {
        Self {
            snapshots: SnapshotStore::new(&host.run_dir),
            host,
            windowing,
            quit,
        }
    }

    /// Исполняет одну строку и возвращает ответ. Ошибки не теряются: любая становится `Reply::Failure` с причиной.
    fn execute_line(&self, line: &str) -> Reply {
        let transport = match parse_transport_line(line) {
            Ok(transport) => transport,
            Err(error) => return Reply::failure(error.to_string()),
        };
        match transport {
            TransportCommand::WindowSize(request) => match self.windowing.resize_window(request) {
                Ok(applied) => Reply::Window(applied),
                Err(error) => Reply::failure(error.to_string()),
            },
            TransportCommand::Screen(side) => match self.windowing.move_screen(side) {
                Ok(outcome) => Reply::Screen(outcome),
                Err(error) => Reply::failure(error.to_string()),
            },
            TransportCommand::SceneList => self.list_scenes(),
            TransportCommand::SceneOpen(name_or_path) => self.open_scene(&name_or_path),
            // Повтор запоминается в папке данных, поэтому идёт через хозяина, а не прямо в сеанс агента.
            TransportCommand::Agent {
                command: AgentCommand::Repeat(at_end),
                ..
            } => match self.host.set_end_of_material(at_end) {
                Ok(()) => Reply::Done,
                Err(error) => Reply::failure(error.to_string()),
            },
            TransportCommand::Agent { command, snapshot_path } => self.run_agent(&command, snapshot_path),
        }
    }

    /// Команда приложения: сеанс агента собирается над текущим запуском.
    fn run_agent(&self, command: &AgentCommand, snapshot_path: Option<PathBuf>) -> Reply {
        if *command == AgentCommand::Quit {
            self.quit.request();
            return Reply::Done;
        }
        let Some(session) = self.host.session() else {
            return Reply::failure("идёт смена сцены: приложение перезапускается, повторите чуть позже");
        };
        match agent_session(&session).execute(command) {
            Ok(reply) => reply_line(reply, &self.snapshots, snapshot_path, &self.quit),
            Err(error) => Reply::failure(self.explain(&error.to_string())),
        }
    }

    fn list_scenes(&self) -> Reply {
        match scan_scenes(&self.host.scenes_root) {
            Ok(rows) => Reply::Report(json!({
                "root": self.host.scenes_root,
                "scenes": rows.iter().map(|row| row.report()).collect::<Vec<Value>>(),
            })),
            Err(error) => Reply::failure(format!(
                "папка сцен {} не читается: {error}",
                self.host.scenes_root.display()
            )),
        }
    }

    /// Открывает сцену и отвечает, когда приложение перезапущено. Путь разрешается от папки процесса сборки,
    /// поэтому клиенту удобнее давать имя сцены или абсолютный путь.
    fn open_scene(&self, name_or_path: &str) -> Reply {
        let current_dir = match std::env::current_dir() {
            Ok(current_dir) => current_dir,
            Err(error) => return Reply::failure(format!("текущая папка не определена: {error}")),
        };
        let directory = resolve_scene(name_or_path, &self.host.scenes_root, &current_dir);
        match self.host.open_scene(VirtualDevicePlan::single(&directory)) {
            Ok(()) => Reply::Report(json!({ "scene": directory })),
            Err(error) => Reply::failure(error.to_string()),
        }
    }

    /// Дописывает к причине отказа, почему видеокарта не поднялась: без этого «снимок не получен» нельзя
    /// отличить от «видеокарты нет» (оконные тесты решают по этому, пропускать ли себя).
    fn explain(&self, reason: &str) -> String {
        match self.host.gpu_failure() {
            Some(failure) => format!("{reason}; видеокарта не поднялась: {failure}"),
            None => reason.to_owned(),
        }
    }
}

impl LineHandler for CommandExecutor {
    fn run_line(&self, line: &str) -> Reply {
        self.execute_line(line)
    }
}

/// Ответ приложения на языке сокета: снимок пишется файлом, `quit` поднимает сигнал.
pub fn reply_line(
    reply: AgentReply,
    snapshots: &SnapshotStore,
    snapshot_path: Option<PathBuf>,
    quit: &QuitSignal,
) -> Reply {
    match reply {
        AgentReply::Done => Reply::Done,
        AgentReply::Snapshot(image) => match snapshots.save(&image, snapshot_path) {
            Ok(saved) => Reply::Snapshot {
                path: saved.path,
                width: saved.width,
                height: saved.height,
            },
            Err(error) => Reply::failure(error.to_string()),
        },
        AgentReply::Journal(snapshot) => Reply::Journal(JournalSummary::from(&snapshot)),
        AgentReply::Report(report) => Reply::Report(report),
        AgentReply::Quit => {
            quit.request();
            Reply::Done
        }
    }
}

/// Сеанс агента над текущим запуском приложения.
fn agent_session(session: &Session) -> AgentSession {
    AgentSession::new(
        Arc::clone(&session.control),
        session.prompts.clone(),
        session.journal.clone(),
    )
    .with_hooks(session.hooks.clone())
}
