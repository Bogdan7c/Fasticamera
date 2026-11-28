//! Конфиг хранилища настроек: имя файла, режим, частота записи.

use serde::{Deserialize, Serialize};

/// Самый длинный допустимый интервал между записями: больше — правка успеет потеряться при закрытии.
const MAX_WRITE_INTERVAL_MS: u64 = 10_000;
/// Самое длинное ожидание `flush` и закрытия.
const MAX_FLUSH_TIMEOUT_MS: u64 = 30_000;

/// Где живут настройки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreMode {
    /// Файл в папке приложения — рабочий режим.
    #[default]
    File,
    /// Только память, файлов не создаём (тесты экрана, режимы без диска).
    InMemory,
}

/// Ошибка проверки конфига; в тексте всегда есть имя поля.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// Имя файла пусто или с разделителем пути.
    #[error("file_name: недопустимое имя файла {value:?} (нужно простое имя без каталогов)")]
    InvalidFileName {
        /// Что пришло.
        value: String,
    },
    /// Суффикс временного файла пуст: временный файл совпал бы с основным.
    #[error("temp_file_suffix: суффикс временного файла не должен быть пустым")]
    EmptyTempSuffix,
    /// Интервал записи слишком велик.
    #[error("min_write_interval_ms: {value} мс больше допустимых {MAX_WRITE_INTERVAL_MS} мс")]
    WriteIntervalTooLong {
        /// Что пришло.
        value: u64,
    },
    /// Ожидание сброса нулевое или слишком длинное.
    #[error("flush_timeout_ms: {value} мс вне допустимого (от 1 до {MAX_FLUSH_TIMEOUT_MS} мс)")]
    FlushTimeoutOutOfRange {
        /// Что пришло.
        value: u64,
    },
}

/// Настройки самого хранилища (не пользовательские настройки).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StoreConfig {
    /// Имя файла в папке приложения.
    pub file_name: String,
    /// Суффикс временного файла записи (`settings.json.tmp`).
    pub temp_file_suffix: String,
    /// Режим хранения.
    pub mode: StoreMode,
    /// Не чаще одной записи на диск за столько мс (серия правок склеивается). Как `white.json`: 250.
    pub min_write_interval_ms: u64,
    /// Сколько ждать дописывания при `flush` и закрытии, мс. `[estimate]` 2 с с запасом на медленный флеш.
    pub flush_timeout_ms: u64,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            file_name: "settings.json".to_owned(),
            temp_file_suffix: ".tmp".to_owned(),
            mode: StoreMode::File,
            min_write_interval_ms: 250,
            flush_timeout_ms: 2_000,
        }
    }
}

impl StoreConfig {
    /// Проверяет конфиг; первая найденная ошибка называет поле.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let name = self.file_name.as_str();
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            return Err(ConfigError::InvalidFileName {
                value: self.file_name.clone(),
            });
        }
        if self.temp_file_suffix.is_empty() {
            return Err(ConfigError::EmptyTempSuffix);
        }
        if self.min_write_interval_ms > MAX_WRITE_INTERVAL_MS {
            return Err(ConfigError::WriteIntervalTooLong {
                value: self.min_write_interval_ms,
            });
        }
        if self.flush_timeout_ms == 0 || self.flush_timeout_ms > MAX_FLUSH_TIMEOUT_MS {
            return Err(ConfigError::FlushTimeoutOutOfRange {
                value: self.flush_timeout_ms,
            });
        }
        Ok(())
    }
}
