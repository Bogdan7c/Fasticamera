//! Конфиг инструмента (`tools/desktop/config/tool.json`) и запоминаемые настройки панели.

use std::path::{Path, PathBuf};

use camera_source::EndOfMaterial;
use serde::{Deserialize, Serialize};

use crate::stepped::config::{CompareConfig, FrameExportConfig, InterferenceConfig, SteppingConfig};

/// Имя файла настроек панели в папке данных настольной сборки.
pub const PREFERENCES_FILE_NAME: &str = "simulator.json";
/// Начало пути, которое заменяется домашней папкой.
const HOME_PREFIX: &str = "~/";

/// Почему настройки не прочитаны или не записаны.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// Файл не читается или не пишется.
    #[error("файл настроек {path}: {source}")]
    Io {
        /// Путь файла.
        path: PathBuf,
        /// Причина.
        #[source]
        source: std::io::Error,
    },
    /// Файл не разбирается.
    #[error("файл настроек {path} не разбирается: {source}")]
    Parse {
        /// Путь файла.
        path: PathBuf,
        /// Причина.
        #[source]
        source: serde_json::Error,
    },
    /// Нет переменной HOME.
    #[error("путь «{0}» начинается с ~, а переменная HOME не задана")]
    NoHome(String),
}

/// Конфиг инструмента.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolConfig {
    /// Папка с записанными сценами; `~/…` — от домашней папки.
    pub scenes_root: String,
    /// Пошаговые прогоны: такт экрана и пределы водителя.
    pub stepping: SteppingConfig,
    /// Сравнение двух прогонов.
    pub compare: CompareConfig,
    /// Сила помех в проверке повторяемости.
    pub interference: InterferenceConfig,
    /// Выгрузка кадров без потерь.
    pub frame_export: FrameExportConfig,
}

impl ToolConfig {
    /// Читает конфиг инструмента.
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        let text = std::fs::read_to_string(path).map_err(|source| io_error(path, source))?;
        serde_json::from_str(&text).map_err(|source| parse_error(path, source))
    }

    /// Папка сцен с раскрытой домашней папкой (`home` — значение `HOME`).
    pub fn scenes_root(&self, home: Option<&Path>) -> Result<PathBuf, SettingsError> {
        match self.scenes_root.strip_prefix(HOME_PREFIX) {
            Some(rest) => home
                .map(|home| home.join(rest))
                .ok_or_else(|| SettingsError::NoHome(self.scenes_root.clone())),
            None => Ok(PathBuf::from(&self.scenes_root)),
        }
    }
}

/// Что панель запоминает между запусками.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    /// Повторять ли сцену в конце (решение владельца: по умолчанию да).
    pub repeat: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self { repeat: true }
    }
}

impl Preferences {
    /// Настройки из папки данных; файла ещё нет — значения по умолчанию.
    pub fn load(app_dir: &Path) -> Result<Self, SettingsError> {
        let path = app_dir.join(PREFERENCES_FILE_NAME);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|source| parse_error(&path, source)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(io_error(&path, source)),
        }
    }

    /// Запоминает настройки в папке данных.
    pub fn save(self, app_dir: &Path) -> Result<(), SettingsError> {
        let path = app_dir.join(PREFERENCES_FILE_NAME);
        let text = serde_json::json!(self).to_string();
        std::fs::write(&path, text).map_err(|source| io_error(&path, source))
    }

    /// Что делать в конце сцены.
    pub fn at_end(self) -> EndOfMaterial {
        if self.repeat {
            EndOfMaterial::Repeat
        } else {
            EndOfMaterial::HoldLastFrame
        }
    }
}

fn io_error(path: &Path, source: std::io::Error) -> SettingsError {
    SettingsError::Io {
        path: path.to_owned(),
        source,
    }
}

fn parse_error(path: &Path, source: serde_json::Error) -> SettingsError {
    SettingsError::Parse {
        path: path.to_owned(),
        source,
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
