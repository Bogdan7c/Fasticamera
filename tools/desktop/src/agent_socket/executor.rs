//! Исполнение строки сокета над запущенным приложением.
//!
//! Исполнитель связывает три вещи: сеанс агента приложения (`AgentSession`: мышь, клавиши, снимок, журнал),
//! хранилище снимков (PNG пишет инструмент) и оболочку (окно: размер; выход). Он не знает ни сокета, ни окна:
//! сокет приносит строку, окно — через [`WindowControl`], завершение — через [`QuitSignal`].

use std::sync::{Arc, Condvar, Mutex, PoisonError};

use desktop_platform::agent::session::{AgentReply, AgentSession};

use super::protocol::{
    JournalSummary, Reply, ScreenOutcome, ScreenSide, TransportCommand, WindowSizeRequest, parse_transport_line,
};
use super::snapshots::SnapshotStore;
use crate::host::AppHost;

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
    session: AgentSession,
    snapshots: SnapshotStore,
    windowing: Arc<dyn WindowControl>,
    quit: QuitSignal,
}

impl CommandExecutor {
    /// Исполнитель над запущенным приложением.
    pub fn new(host: Arc<AppHost>, windowing: Arc<dyn WindowControl>, quit: QuitSignal) -> Self {
        Self {
            session: AgentSession::new(Arc::clone(&host.control), host.prompts.clone(), host.journal.clone()),
            snapshots: SnapshotStore::new(&host.run_dir),
            host,
            windowing,
            quit,
        }
    }

    /// Исполняет одну строку и возвращает ответ. Ошибки не теряются: любая становится `Reply::Failure` с причиной.
    pub fn run_line(&self, line: &str) -> Reply {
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
            TransportCommand::Agent { command, snapshot_path } => match self.session.execute(&command) {
                Ok(AgentReply::Done) => Reply::Done,
                Ok(AgentReply::Snapshot(image)) => match self.snapshots.save(&image, snapshot_path) {
                    Ok(saved) => Reply::Snapshot {
                        path: saved.path,
                        width: saved.width,
                        height: saved.height,
                    },
                    Err(error) => Reply::failure(error.to_string()),
                },
                Ok(AgentReply::Journal(snapshot)) => Reply::Journal(JournalSummary::from(&snapshot)),
                Ok(AgentReply::Quit) => {
                    self.quit.request();
                    Reply::Done
                }
                Err(error) => Reply::failure(self.explain(&error.to_string())),
            },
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
