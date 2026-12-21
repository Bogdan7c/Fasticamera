//! Клиент сокета агента: подкоманда `ctl`.
//!
//! Находит сокет (`--socket` или последний запуск по ссылке `runs/latest`), отправляет одну строку, печатает
//! ответ. Код выхода — по полю `ok` ответа: так скрипты и агент проверяют успех, не разбирая JSON.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use desktop_platform::storage::{DataRoot, DesktopDirectories, StorageError};

use super::latest_link::LATEST_LINK_NAME;
use super::protocol::snapshot_path_in;
use crate::cli::absolutize_data_root;

/// Имя файла сокета в папке прогона.
pub const SOCKET_FILE_NAME: &str = "control.sock";
/// Сколько клиент ждёт ответа: самая долгая команда — минута паузы или удержания, плюс снимок до 10 с.
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);

/// Почему команда не передана.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Папки данных не найдены.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// Последнего запуска нет: ссылка `latest` не стоит.
    #[error("запущенной сборки не найдено: нет ссылки {link} (запустите fasticamera-desktop или укажите --socket)")]
    NoLatestRun {
        /// Где искали.
        link: PathBuf,
    },
    /// К сокету не подключиться (сборка остановлена или сокет чужой).
    #[error("к сокету {path} не подключиться: {source} (сборка остановлена?)")]
    Connect {
        /// Путь сокета.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Обмен оборвался.
    #[error("обмен с сокетом {path}: {source}")]
    Exchange {
        /// Путь сокета.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Сборка закрыла соединение, не ответив.
    #[error("сборка закрыла соединение, не ответив на команду")]
    NoReply,
    /// Текущая папка не определена, а путь снимка относительный.
    #[error("текущая папка не определена, путь снимка нельзя сделать абсолютным: {0}")]
    CurrentDir(std::io::Error),
}

/// Ищет сокет: заданный явно или у последнего запуска в папке данных.
pub fn resolve_socket(explicit: Option<&Path>, data_root: &DataRoot) -> Result<PathBuf, ClientError> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    let directories = DesktopDirectories::prepare(data_root)?;
    let latest = directories.runs_root.join(LATEST_LINK_NAME);
    if std::fs::symlink_metadata(&latest).is_err() {
        return Err(ClientError::NoLatestRun { link: latest });
    }
    Ok(latest.join(SOCKET_FILE_NAME))
}

/// Делает путь снимка абсолютным относительно текущей папки КЛИЕНТА: сервер разрешил бы его от своей папки.
pub fn absolutize_snapshot_path(line: &str, current_dir: &Path) -> String {
    match snapshot_path_in(line) {
        Some(path) if Path::new(path).is_relative() => {
            format!("snapshot {}", current_dir.join(path).display())
        }
        _ => line.to_owned(),
    }
}

/// Отправляет строку и возвращает ответ (одну строку JSON без перевода строки).
pub fn send_command(socket: &Path, line: &str) -> Result<String, ClientError> {
    let exchange = |source| ClientError::Exchange {
        path: socket.to_path_buf(),
        source,
    };
    let mut stream = UnixStream::connect(socket).map_err(|source| ClientError::Connect {
        path: socket.to_path_buf(),
        source,
    })?;
    stream.set_read_timeout(Some(REPLY_TIMEOUT)).map_err(exchange)?;
    stream
        .write_all(format!("{}\n", line.trim()).as_bytes())
        .map_err(exchange)?;
    stream.flush().map_err(exchange)?;
    let mut reply = String::new();
    let read = BufReader::new(stream).read_line(&mut reply).map_err(exchange)?;
    if read == 0 {
        return Err(ClientError::NoReply);
    }
    Ok(reply.trim_end().to_owned())
}

/// Успех ли по ответу: поле `ok` равно `true`. Нечитаемый ответ — неуспех.
pub fn reply_is_ok(reply: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(reply)
        .ok()
        .and_then(|value| value.get("ok").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

/// Выполняет `ctl`: ищет сокет, отправляет команду, возвращает ответ.
pub fn run_control(
    explicit_socket: Option<&Path>,
    data_root: &DataRoot,
    command_line: &str,
) -> Result<String, ClientError> {
    let current_dir = std::env::current_dir().map_err(ClientError::CurrentDir)?;
    let data_root = absolutize_data_root(data_root.clone(), &current_dir);
    let socket = resolve_socket(
        explicit_socket.map(|path| current_dir.join(path)).as_deref(),
        &data_root,
    )?;
    send_command(&socket, &absolutize_snapshot_path(command_line, &current_dir))
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
