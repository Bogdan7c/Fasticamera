//! Unix-сокет агента: принимает соединения, на каждое — свой поток; строка → исполнитель → строка JSON.
//!
//! Один поток на соединение, потому что команды долгие (`press` держит кнопку, `wait` спит, снимок ждёт кадр) и
//! не должны задерживать друг друга и окно. Окно ими не управляет: все команды идут через `AgentSession`
//! приложения, а оно держит замок управления только на время одного события.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use super::protocol::Reply;

/// Наибольшая длина строки команды, байт. Самая длинная осмысленная — `snapshot` с длинным путём или
/// `text-enter` с именем пресета; 64 КиБ — с большим запасом, и клиент, забывший перевод строки, не съест память.
const MAX_LINE_BYTES: u64 = 64 * 1024;
/// Пауза после сбоя `accept` (например, кончились дескрипторы): иначе цикл крутился бы без отдыха.
const ACCEPT_RETRY_PAUSE: Duration = Duration::from_millis(50);
/// Наибольшая длина пути Unix-сокета по `sockaddr_un` (108 байт с нулём на конце, Linux).
const SOCKET_PATH_LIMIT_BYTES: usize = 107;

/// Почему сервер не запущен.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// Путь сокета не помещается в `sockaddr_un`.
    #[error(
        "путь сокета {path} занимает {length} байт, а Linux позволяет не больше {SOCKET_PATH_LIMIT_BYTES}: \
         задайте короткую папку данных (--data-dir) или короткий TMPDIR"
    )]
    PathTooLong {
        /// Путь.
        path: PathBuf,
        /// Его длина в байтах.
        length: usize,
    },
    /// Сокет не создан.
    #[error("сокет {path}: {source}")]
    Bind {
        /// Путь.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
}

/// Кто исполняет строки сокета: живое приложение или пошаговый сеанс.
pub trait LineHandler: Send + Sync {
    /// Исполняет одну строку. Отказ — тоже ответ ([`Reply::Failure`]).
    fn run_line(&self, line: &str) -> Reply;
}

/// Запущенный сервер сокета.
#[derive(Debug)]
pub struct AgentServer {
    socket_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl AgentServer {
    /// Создаёт сокет по пути `socket_path` и начинает принимать соединения.
    pub fn start(socket_path: PathBuf, executor: Arc<dyn LineHandler>) -> Result<Self, ServerError> {
        check_socket_path_length(&socket_path)?;
        let listener = UnixListener::bind(&socket_path).map_err(|source| ServerError::Bind {
            path: socket_path.clone(),
            source,
        })?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let accept_thread = std::thread::Builder::new()
            .name("agent-socket-accept".to_owned())
            .spawn({
                let shutdown = Arc::clone(&shutdown);
                move || accept_loop(&listener, &executor, &shutdown)
            })
            .map_err(|source| ServerError::Bind {
                path: socket_path.clone(),
                source,
            })?;
        Ok(Self {
            socket_path,
            shutdown,
            accept_thread: Some(accept_thread),
        })
    }

    /// Путь сокета.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Останавливает приём и убирает файл сокета. Уже принятые соединения доживают свои команды сами: потоки
    /// соединений не ждём (команда `wait` может спать до минуты, а процесс завершается).
    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // `accept` блокирует поток: будим его собственным подключением, и он видит флаг остановки.
        if let Err(error) = UnixStream::connect(&self.socket_path) {
            tracing::warn!(%error, "сокет агента не разбужен для остановки");
        }
        if let Some(thread) = self.accept_thread.take()
            && thread.join().is_err()
        {
            tracing::error!("поток приёма сокета агента завершился паникой");
        }
        if let Err(error) = std::fs::remove_file(&self.socket_path) {
            tracing::warn!(path = %self.socket_path.display(), %error, "файл сокета агента не удалён");
        }
    }
}

/// Путь сокета должен поместиться в `sockaddr_un`: иначе `bind` отказал бы невнятно («path must be shorter»).
pub fn check_socket_path_length(socket_path: &Path) -> Result<(), ServerError> {
    let length = socket_path.as_os_str().len();
    if length > SOCKET_PATH_LIMIT_BYTES {
        return Err(ServerError::PathTooLong {
            path: socket_path.to_path_buf(),
            length,
        });
    }
    Ok(())
}

fn accept_loop(listener: &UnixListener, executor: &Arc<dyn LineHandler>, shutdown: &AtomicBool) {
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        match incoming {
            Ok(stream) => {
                let executor = Arc::clone(executor);
                let spawned = std::thread::Builder::new()
                    .name("agent-socket-client".to_owned())
                    .spawn(move || serve_connection(stream, executor.as_ref()));
                if let Err(error) = spawned {
                    tracing::error!(%error, "поток соединения агента не создан");
                }
            }
            Err(error) => {
                tracing::warn!(%error, "соединение с сокетом агента не принято");
                std::thread::sleep(ACCEPT_RETRY_PAUSE);
            }
        }
    }
}

/// Читает строки соединения и отвечает на каждую одной строкой JSON, пока клиент не закроет соединение.
fn serve_connection(stream: UnixStream, executor: &dyn LineHandler) {
    let mut writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(error) => {
            tracing::warn!(%error, "соединение агента не раздвоено на чтение и запись");
            return;
        }
    };
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        // `take` ограничивает строку: без перевода строки в пределах лимита клиент считается неисправным.
        match reader.by_ref().take(MAX_LINE_BYTES).read_line(&mut line) {
            Ok(0) => return,
            Ok(_) if !line.ends_with('\n') && line.len() as u64 >= MAX_LINE_BYTES => {
                // Лимит строки исчерпан: рассинхронизацию потока не лечим, закрываем соединение.
                let reply = Reply::failure(format!("строка длиннее {MAX_LINE_BYTES} байт"));
                if let Err(error) = send_reply(&mut writer, &reply) {
                    tracing::warn!(%error, "ответ агента о длинной строке не отправлен");
                }
                return;
            }
            Ok(_) => {
                let reply = executor.run_line(&line);
                if let Err(error) = send_reply(&mut writer, &reply) {
                    tracing::warn!(%error, "ответ агента не отправлен");
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "чтение команды агента прервано");
                return;
            }
        }
    }
}

fn send_reply(writer: &mut UnixStream, reply: &Reply) -> std::io::Result<()> {
    let mut text = reply.to_json_line();
    text.push('\n');
    writer.write_all(text.as_bytes())?;
    writer.flush()
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
