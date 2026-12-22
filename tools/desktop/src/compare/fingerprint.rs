//! Отпечаток прогона: чем он задан. Прогоны с разными отпечатками не сравниваются — различие было бы ожидаемым.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Имя файла отпечатка в папке прогона.
pub const FINGERPRINT_FILE_NAME: &str = "fingerprint.json";

/// Отпечаток прогона. Пишет тот, кто запускает прогон.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFingerprint {
    /// Сцена (и отрезок, если играли не всю).
    pub scene: String,
    /// Ревизия сборки приложения.
    pub build: String,
    /// Настройки прогона целиком.
    pub settings: Value,
    /// Темп прогона. НЕ участвует в сравнении: предельный и настоящий темп обязаны давать один результат.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace: Option<String>,
}

fn read(folder: &Path) -> Result<RunFingerprint, String> {
    let path = folder.join(FINGERPRINT_FILE_NAME);
    let text = std::fs::read_to_string(&path).map_err(|error| format!("нет отпечатка {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("отпечаток {} не читается: {error}", path.display()))
}

/// Ошибка, если отпечатки не читаются или расходятся в том, что задаёт результат.
pub(super) fn require_equal(left: &Path, right: &Path) -> Result<(), String> {
    let (first, second) = (read(left)?, read(right)?);
    let differing: Vec<&str> = [
        ("scene", first.scene != second.scene),
        ("build", first.build != second.build),
        ("settings", first.settings != second.settings),
    ]
    .into_iter()
    .filter_map(|(name, differs)| differs.then_some(name))
    .collect();
    if differing.is_empty() {
        Ok(())
    } else {
        Err(format!("разные отпечатки прогонов: {}", differing.join(", ")))
    }
}
