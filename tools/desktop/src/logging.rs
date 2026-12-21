//! Логи процесса: те же правила, что у приложения на телефоне.
//!
//! Подписчика `tracing` ставит владелец процесса (инструмент), а не `desktop-platform` (там в одном тестовом
//! процессе собирается несколько приложений). Фильтр берётся из `log_filter` конфига запуска — того же файла,
//! который читает приложение; приёмник логов — продуктовый `install_global_logging` (на ПК он пишет в stderr).

use std::path::{Path, PathBuf};

use fasticamera::logging::{LoggingError, install_global_logging};
use fasticamera::runtime_config::{ConfigError, LogFilter};

/// Имя поля фильтра в конфиге запуска.
const LOG_FILTER_FIELD: &str = "log_filter";

/// Почему логи не настроены.
#[derive(Debug, thiserror::Error)]
pub enum LoggingSetupError {
    /// Конфиг не читается.
    #[error("конфиг {path} не читается: {source}")]
    Read {
        /// Путь к конфигу.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Конфиг — не JSON.
    #[error("конфиг {path} не JSON: {source}")]
    Json {
        /// Путь к конфигу.
        path: PathBuf,
        /// Причина.
        source: serde_json::Error,
    },
    /// В конфиге нет строки `log_filter`.
    #[error("в конфиге {0} нет строки log_filter")]
    MissingFilter(PathBuf),
    /// Строка фильтра неверна.
    #[error("фильтр логов из конфига {path}: {source}")]
    Filter {
        /// Путь к конфигу.
        path: PathBuf,
        /// Причина.
        source: ConfigError,
    },
    /// Подписчика поставить не вышло.
    #[error(transparent)]
    Install(#[from] LoggingError),
}

/// Ставит глобальные логи с фильтром из конфига запуска `config_path`.
pub fn install_from_config(config_path: &Path) -> Result<(), LoggingSetupError> {
    let text = std::fs::read_to_string(config_path).map_err(|source| LoggingSetupError::Read {
        path: config_path.to_path_buf(),
        source,
    })?;
    let config: serde_json::Value = serde_json::from_str(&text).map_err(|source| LoggingSetupError::Json {
        path: config_path.to_path_buf(),
        source,
    })?;
    let directives = config
        .get(LOG_FILTER_FIELD)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| LoggingSetupError::MissingFilter(config_path.to_path_buf()))?;
    let filter = LogFilter::parse(directives).map_err(|source| LoggingSetupError::Filter {
        path: config_path.to_path_buf(),
        source,
    })?;
    // Повторная установка (второй запуск в том же процессе) — не ошибка: фильтр на процесс один.
    install_global_logging(&filter)?;
    Ok(())
}
