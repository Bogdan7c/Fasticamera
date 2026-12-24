//! Конфиг запуска настольной сборки: тот же формат, что Kotlin присылает телефонному приложению.
//!
//! Основа — файл `config/desktop.json` (или файл, указанный при запуске): паспорт ПК, файл настроек, sRGB на
//! мониторе. Сборка дописывает в него только то, что знает лишь она: папку журнала этого запуска и то, что принёс
//! источник кадров ([`ConfigOverrides`]). Проверку делает тот же `RuntimeConfig::from_json`, что на телефоне:
//! неверный конфиг — ошибка запуска, а не догадка.

use std::path::Path;

use camera_source::SourceDevice;
use fasticamera::runtime_config::RuntimeConfig;
use serde_json::{Map, Value};

use crate::still::heif_config::DesktopStillConfig;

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
    /// Секция настроек снимка ПК неверна.
    #[error("секция still конфига настольной сборки: {0}")]
    Still(String),
    /// Конфиг не прошёл проверку запуска приложения.
    #[error("конфиг настольной сборки отвергнут проверкой запуска: {0}")]
    Rejected(String),
}

/// Кто задаёт экспозицию кадров источника.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SourceExposure {
    /// Камера исполняет запросы приложения (живая камера, заглушка).
    #[default]
    Controlled,
    /// Экспозиция уже записана в кадрах: просьбы автоэкспозиции не исполняются, ждать их нечего.
    Recorded,
}

/// Что источник кадров меняет в конфиге запуска на этот прогон. Пусто — конфиг только из основы.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConfigOverrides {
    /// Чьё это устройство: по нему выбираются профили шума, оптики и движения.
    pub device: Option<SourceDevice>,
    /// Имя файла настроек источника в папке приложения.
    pub settings_file: Option<&'static str>,
    /// Имя файла памяти белого источника в папке приложения.
    pub white_file: Option<&'static str>,
    /// Исполняет ли источник экспозицию.
    pub exposure: SourceExposure,
}

/// Готовый конфиг: текст (его же получает сцена как `launch_config_text`) и разобранное значение.
pub struct DesktopConfig {
    /// Текст конфига после дописывания.
    pub text: String,
    /// Разобранный и проверенный конфиг.
    pub runtime: RuntimeConfig,
    /// Настройки снимка самой настольной сборки (секция `still`); приложению не передаются.
    pub still: DesktopStillConfig,
}

/// Читает основу из файла и собирает конфиг запуска.
pub fn load_desktop_config(
    base_path: &Path,
    journals_dir: &Path,
    overrides: &ConfigOverrides,
) -> Result<DesktopConfig, DesktopConfigError> {
    let base = std::fs::read_to_string(base_path).map_err(|source| DesktopConfigError::Read {
        path: base_path.display().to_string(),
        source,
    })?;
    desktop_config_from_text(&base, journals_dir, overrides)
}

/// Собирает конфиг из текста основы: журнал «чёрного ящика» пишет в папку журналов настольной сборки.
pub fn desktop_config_from_text(
    base: &str,
    journals_dir: &Path,
    overrides: &ConfigOverrides,
) -> Result<DesktopConfig, DesktopConfigError> {
    let mut root: Value =
        serde_json::from_str(base).map_err(|error| DesktopConfigError::NotAnObject(error.to_string()))?;
    let Some(object) = root.as_object_mut() else {
        return Err(DesktopConfigError::NotAnObject("корень — не объект".to_owned()));
    };
    // Остальные поля секции журнала (тумблер запуска, слои) основа задаёт сама; сборка ставит только каталог.
    section(object, "flight_recorder")?.insert(
        "directory".to_owned(),
        Value::String(journals_dir.to_string_lossy().into_owned()),
    );
    apply_overrides(object, overrides)?;
    let still = take_still_section(object)?;
    let text = root.to_string();
    let runtime = RuntimeConfig::from_json(&text).map_err(|error| DesktopConfigError::Rejected(error.to_string()))?;
    Ok(DesktopConfig { text, runtime, still })
}

/// Вынимает секцию `still`: это настройки ПК, проверка запуска приложения о них не знает. Нет секции — умолчания.
fn take_still_section(root: &mut Map<String, Value>) -> Result<DesktopStillConfig, DesktopConfigError> {
    let still: DesktopStillConfig = match root.remove("still") {
        Some(section) => {
            serde_json::from_value(section).map_err(|error| DesktopConfigError::Still(error.to_string()))?
        }
        None => DesktopStillConfig::default(),
    };
    still.validate().map_err(DesktopConfigError::Still)?;
    Ok(still)
}

/// Дописывает в конфиг то, что принёс источник кадров.
fn apply_overrides(root: &mut Map<String, Value>, overrides: &ConfigOverrides) -> Result<(), DesktopConfigError> {
    if let Some(device) = &overrides.device {
        let passport = section(root, "device")?;
        passport.insert("make".to_owned(), Value::String(device.make.clone()));
        passport.insert("model".to_owned(), Value::String(device.model.clone()));
    }
    if let Some(file_name) = overrides.settings_file {
        let store = section(root, "app_config")?;
        store.insert("file_name".to_owned(), Value::String(file_name.to_owned()));
        // Режим «в памяти» основы не прочитал бы настройки материала вовсе.
        store.insert("mode".to_owned(), Value::String("file".to_owned()));
    }
    if let Some(file_name) = overrides.white_file {
        let memory = section(section(root, "camera")?, "white_memory")?;
        memory.insert("file_name".to_owned(), Value::String(file_name.to_owned()));
        memory.insert("mode".to_owned(), Value::String("file".to_owned()));
    }
    if overrides.exposure == SourceExposure::Recorded {
        // На телефоне новый поток (смена объектива, повтор сцены) держит прежний кадр на экране, пока наша
        // автоэкспозиция не вывела уровень к цели. У записи выводить нечего: без этого каждый такой стык замирал бы
        // на весь срок удержания (`max_hold_ms`, полторы секунды) вместо записанных кадров.
        let continuity = section(section(section(root, "render")?, "viewfinder")?, "continuity")?;
        continuity.insert("reveal_exposure".to_owned(), Value::String("ignore".to_owned()));
    }
    Ok(())
}

/// Секция конфига по имени; нет — создаётся пустой.
fn section<'config>(
    parent: &'config mut Map<String, Value>,
    name: &str,
) -> Result<&'config mut Map<String, Value>, DesktopConfigError> {
    parent
        .entry(name)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| DesktopConfigError::NotAnObject(format!("секция {name} — не объект")))
}
