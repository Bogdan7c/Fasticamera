//! Конфиг запуска настольной сборки: тот же формат, что Kotlin присылает телефонному приложению.
//!
//! Основа — файл `config/desktop.json` (или файл, указанный при запуске): паспорт ПК, файл настроек, sRGB на
//! мониторе. Сборка дописывает в него только то, что знает лишь она, — папку журнала этого запуска. Проверку
//! делает тот же `RuntimeConfig::from_json`, что на телефоне: неверный конфиг — ошибка запуска, а не догадка.

use std::path::Path;

use fasticamera::runtime_config::RuntimeConfig;
use serde_json::{Map, Value};

/// Конфиг не собрался.
#[derive(Debug, thiserror::Error)]
pub enum DesktopConfigError {
    /// Файл основы не читается.
    #[error("конфиг настольной сборки {path} не читается: {source}")]
    Read {
        /// Путь к файлу.
        path: String,
        /// Причина.
        source: std::io::Error,
    },
    /// Основа — не JSON-объект.
    #[error("конфиг настольной сборки не JSON-объект: {0}")]
    NotAnObject(String),
    /// Конфиг не прошёл проверку запуска приложения.
    #[error("конфиг настольной сборки отвергнут проверкой запуска: {0}")]
    Rejected(String),
}

/// Готовый конфиг: текст (его же получает сцена как `launch_config_text`) и разобранное значение.
pub struct DesktopConfig {
    /// Текст конфига после дописывания.
    pub text: String,
    /// Разобранный и проверенный конфиг.
    pub runtime: RuntimeConfig,
}

/// Читает основу из файла и собирает конфиг запуска.
pub fn load_desktop_config(base_path: &Path, journals_dir: &Path) -> Result<DesktopConfig, DesktopConfigError> {
    let base = std::fs::read_to_string(base_path).map_err(|source| DesktopConfigError::Read {
        path: base_path.display().to_string(),
        source,
    })?;
    desktop_config_from_text(&base, journals_dir)
}

/// Собирает конфиг из текста основы: журнал «чёрного ящика» пишет в папку журналов настольной сборки.
pub fn desktop_config_from_text(base: &str, journals_dir: &Path) -> Result<DesktopConfig, DesktopConfigError> {
    let mut root: Value =
        serde_json::from_str(base).map_err(|error| DesktopConfigError::NotAnObject(error.to_string()))?;
    let Some(object) = root.as_object_mut() else {
        return Err(DesktopConfigError::NotAnObject("корень — не объект".to_owned()));
    };
    // Остальные поля секции журнала (тумблер запуска, слои) основа задаёт сама; сборка ставит только каталог.
    let recorder = object
        .entry("flight_recorder")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(recorder) = recorder.as_object_mut() else {
        return Err(DesktopConfigError::NotAnObject(
            "секция flight_recorder — не объект".to_owned(),
        ));
    };
    recorder.insert(
        "directory".to_owned(),
        Value::String(journals_dir.to_string_lossy().into_owned()),
    );
    let text = root.to_string();
    let runtime = RuntimeConfig::from_json(&text).map_err(|error| DesktopConfigError::Rejected(error.to_string()))?;
    Ok(DesktopConfig { text, runtime })
}
