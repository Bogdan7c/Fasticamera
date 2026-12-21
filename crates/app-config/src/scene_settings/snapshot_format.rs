//! Конверт снимка настроек для RAW-сцены (решение E137) и его запись в текст.
//!
//! Что лежит в сцене: действующие настройки, снятые у их владельца в приложении, уже с применёнными
//! закрепами запуска, и список имён этих закрепов. Закрепы применяет вызывающий (приложение); здесь
//! хранятся только их имена, чтобы порт знал, какие значения не из файла настроек.
//!
//! Документ внутри конверта — `{ "schema_version": N, "settings": {...} }`: только то, что нужно сцене.
//! Память съёмки (`shooting`) и метки переноса (`imported`) — состояние жизни файла на диске, а не
//! действующие настройки; действующее состояние движка в сцену попадает отдельными записями-входами.
//! Читатель принимает и такой документ, и полный `settings.json`.

use serde_json::{Value, json};
use settings_contract::AppSettings;

use super::tolerant_tree::SettingsJsonError;
use crate::schema::CURRENT_SCHEMA_VERSION;

/// Значение поля `format` у конверта. Число после слэша — версия самого конверта.
pub const SETTINGS_SNAPSHOT_FORMAT: &str = "fasticamera.settings-snapshot/1";

pub(crate) const FORMAT_FIELD: &str = "format";
pub(crate) const DOCUMENT_FIELD: &str = "document";
pub(crate) const PINNED_FIELD: &str = "pinned";

/// Делает текст снимка настроек для сцены: конверт с документом текущей схемы и именами закрепов.
///
/// Текст читаемый (с отступами): сцену иногда смотрят глазами.
pub fn settings_snapshot_text(settings: &AppSettings, pinned: &[String]) -> Result<String, SettingsJsonError> {
    let settings_json = serde_json::to_value(settings).map_err(|error| SettingsJsonError(error.to_string()))?;
    let envelope = json!({
        FORMAT_FIELD: SETTINGS_SNAPSHOT_FORMAT,
        DOCUMENT_FIELD: {
            crate::schema::SCHEMA_VERSION_FIELD: CURRENT_SCHEMA_VERSION,
            "settings": settings_json,
        },
        PINNED_FIELD: pinned,
    });
    serde_json::to_string_pretty(&envelope).map_err(|error| SettingsJsonError(error.to_string()))
}

/// Корень снимка, разобранный на части: документ настроек и имена закрепов.
pub(crate) struct SnapshotParts {
    /// Корень был конвертом (есть `format`), а не «голым» документом.
    pub is_envelope: bool,
    pub document: Value,
    pub pinned: Vec<String>,
}

/// Почему корень снимка не опознан.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvelopeError {
    /// Поле `format` есть, но это не наш конверт (другое слово или более новая версия конверта).
    #[error("неизвестный формат конверта: {found}")]
    UnknownFormat {
        /// Что написано в `format`.
        found: String,
    },
    /// Конверт нашего формата, но собран неверно.
    #[error("конверт собран неверно: {reason}")]
    Malformed {
        /// Что не так.
        reason: String,
    },
}

/// Делит корень снимка: конверт (есть `format`) или «голый» документ (сцены sim-04 — копия `settings.json`).
/// Корень обязан быть объектом — это проверяет вызывающий до вызова.
pub(crate) fn split_snapshot_root(root: Value) -> Result<SnapshotParts, EnvelopeError> {
    let Value::Object(mut fields) = root else {
        return Err(EnvelopeError::Malformed {
            reason: "корень не объект JSON".to_owned(),
        });
    };
    let Some(format) = fields.remove(FORMAT_FIELD) else {
        // Нет `format` — это «голый» документ: возвращаем его целиком, закрепов нет.
        return Ok(SnapshotParts {
            is_envelope: false,
            document: Value::Object(fields),
            pinned: Vec::new(),
        });
    };
    match format.as_str() {
        Some(SETTINGS_SNAPSHOT_FORMAT) => {}
        _ => {
            return Err(EnvelopeError::UnknownFormat {
                found: format.to_string(),
            });
        }
    }
    let document = fields.remove(DOCUMENT_FIELD).ok_or_else(|| EnvelopeError::Malformed {
        reason: "нет поля document".to_owned(),
    })?;
    let pinned = match fields.remove(PINNED_FIELD) {
        // Конверт без списка закрепов = закрепов не было.
        None => Vec::new(),
        Some(list) => parse_pinned_names(&list)?,
    };
    Ok(SnapshotParts {
        is_envelope: true,
        document,
        pinned,
    })
}

/// Список закрепов обязан быть массивом строк.
fn parse_pinned_names(list: &Value) -> Result<Vec<String>, EnvelopeError> {
    let malformed = || EnvelopeError::Malformed {
        reason: "pinned должен быть массивом строк".to_owned(),
    };
    list.as_array()
        .ok_or_else(malformed)?
        .iter()
        .map(|name| name.as_str().map(str::to_owned).ok_or_else(malformed))
        .collect()
}
