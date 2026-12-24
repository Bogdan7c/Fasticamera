//! Интерактивный пошаговый сеанс: агент сам шагает, нажимает и смотрит, а результат остаётся повторяемым.
//!
//! Приложение ведёт один поток — тот, что запустил сеанс. Соединения сокета только приносят ему строки и ждут ответа:
//! две команды сразу не выполняются никогда. Между командами время сцены стоит, поэтому то, как долго агент думает,
//! на прогон не влияет.
//!
//! Шаги: `play N` (кадров), `play to N` (по кадр N материала включительно), `play rest`, `tick [N]`, `status`,
//! `set ПУТЬ=JSON` (настройка поверх записанной), `finish`. Остальное — обычные команды агента (`tap`, `drag`, `snapshot`, `journal`…): их длительности идут по
//! часам сцены. Командам, которые сами правят темпом, здесь отказ: время ведёт водитель.

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};

use desktop_platform::agent::command::AgentCommand;
use desktop_platform::agent::session::AgentSession;
use desktop_platform::stepping::StepOutcome;
use serde_json::json;

use super::args::{PlayArgs, SettingOverride, parse_override};
use super::play::{PlayError, PlaySummary, PreparedRun, RunLead, StepCounts};
use super::preparation::{PreparationError, override_setting};
use crate::agent_socket::client::SOCKET_FILE_NAME;
use crate::agent_socket::executor::{QuitSignal, reply_line};
use crate::agent_socket::protocol::{Reply, TransportCommand, parse_transport_line};
use crate::agent_socket::server::{AgentServer, LineHandler, ServerError};
use crate::agent_socket::snapshots::SnapshotStore;

/// Почему сеанс не состоялся.
#[derive(Debug, thiserror::Error)]
pub enum InteractiveError {
    /// Прогон.
    #[error(transparent)]
    Play(#[from] PlayError),
    /// Сокет.
    #[error("сокет агента: {0}")]
    Server(#[from] ServerError),
}

/// Команда сеанса.
#[derive(Debug, Clone, PartialEq)]
enum SessionCommand {
    /// Сыграть столько кадров.
    PlayFrames(NonZeroU64),
    /// Сыграть по этот кадр материала включительно.
    PlayTo(u64),
    /// Доиграть до конца.
    PlayRest,
    /// Столько тиков экрана (кадры, чей срок наступил, подаются тоже).
    Ticks(NonZeroU64),
    /// Настройка поверх записанной.
    Set(SettingOverride),
    /// Где прогон.
    Status,
    /// Закончить: приложение останавливается, итог пишется.
    Finish,
    /// Команда приложению.
    App {
        command: AgentCommand,
        snapshot_path: Option<PathBuf>,
    },
}

/// Разбирает строку сеанса; `Err` — готовый отказ для агента.
fn parse_line(line: &str) -> Result<SessionCommand, String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let count = |text: &str| {
        text.parse::<NonZeroU64>()
            .map_err(|_| format!("«{text}» — не число больше нуля"))
    };
    match words.as_slice() {
        ["play", "rest"] => Ok(SessionCommand::PlayRest),
        ["play", "to", frame] => frame
            .parse()
            .map(SessionCommand::PlayTo)
            .map_err(|_| format!("«{frame}» — не номер кадра")),
        ["play", frames] => count(frames).map(SessionCommand::PlayFrames),
        ["play", ..] => Err("play ждёт: play N | play to N | play rest".to_owned()),
        ["tick"] => Ok(SessionCommand::Ticks(NonZeroU64::MIN)),
        ["tick", ticks] => count(ticks).map(SessionCommand::Ticks),
        ["set", assignment] => parse_override(assignment)
            .map(SessionCommand::Set)
            .ok_or_else(|| "set ждёт: set ПУТЬ=ЗНАЧЕНИЕ_JSON без пробелов".to_owned()),
        ["status"] => Ok(SessionCommand::Status),
        ["finish" | "quit"] => Ok(SessionCommand::Finish),
        _ => match parse_transport_line(line).map_err(|error| error.to_string())? {
            TransportCommand::Agent { command, .. } if drives_time(&command) => {
                Err("в пошаговом сеансе время ведёт водитель: play N, play to N, tick N".to_owned())
            }
            TransportCommand::Agent { command, snapshot_path } => Ok(SessionCommand::App { command, snapshot_path }),
            _ => Err("команда доступна только обычной сборке (окно или --headless)".to_owned()),
        },
    }
}

/// Правит ли команда темпом или местом материала.
fn drives_time(command: &AgentCommand) -> bool {
    matches!(
        command,
        AgentCommand::Pause
            | AgentCommand::Resume
            | AgentCommand::StepStill(_)
            | AgentCommand::Speed(_)
            | AgentCommand::FreezeTime
            | AgentCommand::UnfreezeTime
            | AgentCommand::StepExact
            | AgentCommand::Restart
            | AgentCommand::Repeat(_)
    )
}

/// Строка из сокета и куда вернуть ответ.
struct Request {
    command: SessionCommand,
    answer: SyncSender<Reply>,
}

/// Передаёт строки соединений потоку, который ведёт приложение.
struct Queue {
    requests: Mutex<SyncSender<Request>>,
}

impl LineHandler for Queue {
    fn run_line(&self, line: &str) -> Reply {
        const FINISHED: &str = "сеанс закончен";
        let command = match parse_line(line) {
            Ok(command) => command,
            Err(reason) => return Reply::failure(reason),
        };
        let (answer, answered) = mpsc::sync_channel(1);
        let requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if requests.send(Request { command, answer }).is_err() {
            return Reply::failure(FINISHED);
        }
        answered.recv().unwrap_or_else(|_| Reply::failure(FINISHED))
    }
}

/// Открывает сеанс и живёт до команды `finish`. `ready` узнаёт путь сокета, когда приложение готово.
///
/// # Errors
/// [`InteractiveError`].
pub fn run_interactive(args: &PlayArgs, ready: impl FnOnce(&std::path::Path)) -> Result<PlaySummary, InteractiveError> {
    let mut run = PreparedRun::prepare(args, RunLead::Agent)?;
    let (sender, requests) = mpsc::sync_channel(1);
    let handler = Arc::new(Queue {
        requests: Mutex::new(sender),
    });
    let server = AgentServer::start(run.run_dir.join(SOCKET_FILE_NAME), handler)?;
    ready(server.socket_path());
    let served = serve(&mut run, &requests);
    // Ответ `finish` агент получает после остановки: тогда итог уже лежит в папке.
    let finishing = match served {
        Ok(answer) => answer,
        Err(error) => {
            server.stop();
            return Err(error.into());
        }
    };
    let summary = run.finish();
    if let Some(answer) = finishing {
        let reply = match &summary {
            Ok(summary) => Reply::Report(json!(summary)),
            Err(error) => Reply::failure(error.to_string()),
        };
        // Агент мог закрыть соединение, не дождавшись: итог всё равно в папке прогона.
        let _agent_gone = answer.send(reply);
    }
    server.stop();
    Ok(summary?)
}

/// Исполняет команды до `finish`; возвращает, кому ответить об окончании.
fn serve(run: &mut PreparedRun, requests: &Receiver<Request>) -> Result<Option<SyncSender<Reply>>, PlayError> {
    let snapshots = SnapshotStore::new(&run.run_dir);
    while let Ok(Request { command, answer }) = requests.recv() {
        let reply = match command {
            SessionCommand::Finish => return Ok(Some(answer)),
            SessionCommand::Status => status(run, None),
            SessionCommand::PlayRest => {
                let outcome = run.play_until(|_, _| false)?;
                status(run, Some(outcome))
            }
            SessionCommand::PlayFrames(frames) => {
                let target = run.session.driver.totals().frames + frames.get();
                let outcome = run.play_until(|_, totals| totals.frames >= target)?;
                status(run, Some(outcome))
            }
            SessionCommand::PlayTo(last) => {
                let outcome = run.play_until(|outcome, _| {
                    matches!(
                        outcome,
                        StepOutcome::Frame(frame) | StepOutcome::FrameUnreadable(frame) | StepOutcome::FrameLost(frame)
                            if frame.index >= last
                    )
                })?;
                status(run, Some(outcome))
            }
            SessionCommand::Ticks(ticks) => {
                let target = run.session.driver.totals().ticks + ticks.get();
                let outcome = run.play_until(|_, totals| totals.ticks >= target)?;
                status(run, Some(outcome))
            }
            SessionCommand::Set(setting) => {
                let director = run.session.app().run_director();
                match override_setting(&mut run.session.driver, &director, &setting) {
                    Ok(()) => status(run, None),
                    // Отказ приложения — ответ агенту; сеанс живёт дальше.
                    Err(refused @ PreparationError::Setting { .. }) => Reply::failure(refused.to_string()),
                    Err(broken) => return Err(broken.into()),
                }
            }
            SessionCommand::App { command, snapshot_path } => app_command(run, &snapshots, command, snapshot_path)?,
        };
        // Агент мог закрыть соединение, не дождавшись: команда уже выполнена, сеанс живёт дальше.
        let _agent_gone = answer.send(reply);
    }
    Ok(None)
}

/// Команда приложению — поручением водителя: жест или снимок ждут часов сцены, а их двигает он.
fn app_command(
    run: &mut PreparedRun,
    snapshots: &SnapshotStore,
    command: AgentCommand,
    snapshot_path: Option<PathBuf>,
) -> Result<Reply, PlayError> {
    let app = run.session.app();
    let agent = AgentSession::new(Arc::clone(&app.control), app.prompts.clone(), app.journal.clone())
        .with_hooks(app.agent_hooks());
    let outcome = run
        .session
        .driver
        .run_job("agent-command", move || agent.execute(&command))?;
    Ok(match outcome {
        // `quit` до приложения не доходит (это `finish`), поэтому сигнал никто не ждёт.
        Ok(reply) => reply_line(reply, snapshots, snapshot_path, &QuitSignal::new()),
        Err(error) => Reply::failure(error.to_string()),
    })
}

fn status(run: &PreparedRun, last: Option<StepOutcome>) -> Reply {
    Reply::Report(json!({
        "steps": StepCounts::from(run.session.driver.totals()),
        "finished": last == Some(StepOutcome::Finished),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_words_are_parsed_and_app_commands_pass_through() {
        let count = |value| NonZeroU64::new(value).unwrap();
        assert_eq!(parse_line("play 5"), Ok(SessionCommand::PlayFrames(count(5))));
        assert_eq!(parse_line(" play to 0 "), Ok(SessionCommand::PlayTo(0)));
        assert_eq!(parse_line("play rest"), Ok(SessionCommand::PlayRest));
        assert_eq!(parse_line("tick"), Ok(SessionCommand::Ticks(count(1))));
        assert!(matches!(
            parse_line("set video.fps=\"fps30\""),
            Ok(SessionCommand::Set(setting)) if setting.path == "video.fps" && setting.value == "fps30"
        ));
        assert!(parse_line("set video.fps").is_err());
        assert_eq!(parse_line("quit"), Ok(SessionCommand::Finish));
        assert_eq!(
            parse_line("snapshot /tmp/a.png"),
            Ok(SessionCommand::App {
                command: AgentCommand::Snapshot,
                snapshot_path: Some(PathBuf::from("/tmp/a.png"))
            })
        );
    }

    #[test]
    fn commands_that_drive_time_or_belong_to_the_window_are_refused() {
        for line in ["pause", "speed 4", "freeze", "step-exact", "restart", "repeat on"] {
            assert!(parse_line(line).unwrap_err().contains("время ведёт водитель"), "{line}");
        }
        for line in ["background", "scene list", "window-size 10 10"] {
            assert!(parse_line(line).unwrap_err().contains("обычной сборке"), "{line}");
        }
        for line in ["play 0", "play", "play to x", "tick -1"] {
            assert!(parse_line(line).is_err(), "{line}");
        }
    }
}
