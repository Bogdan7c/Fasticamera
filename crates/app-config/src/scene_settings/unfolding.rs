//! Терпимое развёртывание снимка настроек (решение E142).
//!
//! Принимает и конверт ([`super::settings_snapshot_text`]), и «голый» документ `settings.json` любой
//! поддерживаемой схемы (так выглядят сцены sim-04). Старая схема проходит теми же миграциями, что и файл
//! на телефоне. Дальше всё разбирается терпимо: чего не понимаем — берём по умолчанию и называем в
//! списке расхождений. Строгое чтение `settings.json` на телефоне этим модулем НЕ меняется.

use serde_json::Value;
use settings_contract::AppSettings;

use super::drift::{DOCUMENT_PATH_PREFIX, SettingsDrift, join_path};
use super::snapshot_format::{EnvelopeError, split_snapshot_root};
use super::tolerant_tree::{SettingsJsonError, TolerantSettingsTree};
use crate::file::strip_legacy_dual_cam_layout;
use crate::removed_settings::strip_removed_settings_groups;
use crate::schema::{CURRENT_SCHEMA_VERSION, MigrationError, SCHEMA_VERSION_FIELD, SchemaPlan};

/// Ключи документа, которые мы знаем. `shooting` и `imported` для сцены не нужны (см. `snapshot_format`),
/// но неизвестными они не являются.
const KNOWN_DOCUMENT_KEYS: [&str; 4] = [SCHEMA_VERSION_FIELD, "settings", "shooting", "imported"];

/// Что получилось из снимка.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsUnfolding {
    /// Настройки: всё понятое из снимка, остальное — по умолчанию.
    pub settings: AppSettings,
    /// Схема документа так, как она записана в снимке (до миграции).
    pub document_schema: u32,
    /// Имена закрепов запуска, применённых к настройкам. У «голого» документа список пуст.
    pub pinned: Vec<String>,
    /// Откуда взят снимок: конверт приложения или «голый» документ (копия `settings.json`).
    pub origin: SnapshotOrigin,
    /// Что пропущено, достроено или отвергнуто. Пусто — снимок сошёлся с нынешними настройками полностью.
    pub drift: Vec<SettingsDrift>,
}

/// Откуда взят снимок настроек.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotOrigin {
    /// Конверт, который записало приложение: действующие настройки с применёнными закрепами (E137).
    Envelope,
    /// «Голый» документ: копия файла `settings.json` с диска (сцены sim-04).
    BareDocument,
}

/// Снимок не удалось развернуть даже терпимо.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsUnfoldError {
    /// Текст не JSON.
    #[error("снимок настроек — не JSON: {0}")]
    NotJson(String),
    /// Корень (или документ внутри конверта) не объект JSON.
    #[error("снимок настроек: ожидался объект JSON")]
    NotAnObject,
    /// Конверт не опознан или собран неверно.
    #[error("снимок настроек: {0}")]
    Envelope(#[from] EnvelopeError),
    /// В документе нет числового `schema_version` не меньше 1: непонятно, по какой схеме читать.
    #[error("в документе настроек нет числового schema_version не меньше 1")]
    MissingSchemaVersion,
    /// Миграция старой схемы не удалась (документ не переносится).
    #[error("миграция схемы документа не удалась: {0}")]
    MigrationFailed(#[from] MigrationError),
    /// Настройки не превращаются в JSON (в продукте не бывает).
    #[error(transparent)]
    Json(#[from] SettingsJsonError),
}

/// Разворачивает текст снимка (конверт или «голый» документ) в настройки и список расхождений.
pub fn unfold_settings_snapshot(text: &str) -> Result<SettingsUnfolding, SettingsUnfoldError> {
    let root: Value = serde_json::from_str(text).map_err(|error| SettingsUnfoldError::NotJson(error.to_string()))?;
    if !root.is_object() {
        return Err(SettingsUnfoldError::NotAnObject);
    }
    let parts = split_snapshot_root(root)?;
    let origin = if parts.is_envelope {
        SnapshotOrigin::Envelope
    } else {
        SnapshotOrigin::BareDocument
    };
    let mut unfolding = unfold_document(parts.document, origin)?;
    unfolding.pinned = parts.pinned;
    Ok(unfolding)
}

/// Разворачивает документ (объект с `schema_version` и `settings`) любой схемы.
fn unfold_document(document: Value, origin: SnapshotOrigin) -> Result<SettingsUnfolding, SettingsUnfoldError> {
    if !document.is_object() {
        return Err(SettingsUnfoldError::NotAnObject);
    }
    let found_schema = document
        .get(SCHEMA_VERSION_FIELD)
        .and_then(Value::as_u64)
        .and_then(|version| u32::try_from(version).ok())
        .filter(|version| *version >= 1)
        .ok_or(SettingsUnfoldError::MissingSchemaVersion)?;

    let mut drift = Vec::new();
    let mut document = if found_schema > CURRENT_SCHEMA_VERSION {
        // Схема новее: шагов миграции «вниз» нет. Разворачиваем терпимо, как есть, и называем это.
        drift.push(SettingsDrift::NewerSchema {
            found: found_schema,
            supported: CURRENT_SCHEMA_VERSION,
        });
        document
    } else {
        SchemaPlan::PRODUCT.migrate(document, found_schema)?
    };
    // Те же подчистки, что и при чтении файла на телефоне: устаревшее вырезается молча, это не расхождение.
    strip_legacy_dual_cam_layout(&mut document);
    strip_removed_settings_groups(&mut document);

    let settings_input = take_settings_input(&mut document, &mut drift);
    let mut tree = TolerantSettingsTree::defaults()?;
    tree.offer(&mut Vec::new(), &settings_input, &mut drift);
    let (mut settings, normalized) = tree.finish()?;
    if origin == SnapshotOrigin::BareDocument {
        // Файл на телефоне после чтения проходит «подготовку к запуску» (живые значения групп с `Reset`
        // сбрасываются, фонарик гаснет, HDR и качество звука выравниваются): настройки в силе — именно такие.
        // Конверт уже снят с владельца ПОСЛЕ запуска: повторная подготовка стёрла бы живые значения сессии.
        settings.prepare_video_for_launch();
    }
    // Неизвестные и недостающие ключи — сравнением формы входа с итогом (так каждый назван один раз).
    compare_shapes(&mut Vec::new(), &settings_input, &normalized, &mut drift);

    Ok(SettingsUnfolding {
        settings,
        document_schema: found_schema,
        pinned: Vec::new(),
        origin,
        drift,
    })
}

/// Достаёт `settings` из документа и называет расхождения на уровне самого документа.
/// Нет `settings` или он не объект — берём пустой объект (всё по умолчанию) и называем это.
fn take_settings_input(document: &mut Value, drift: &mut Vec<SettingsDrift>) -> Value {
    let Some(fields) = document.as_object_mut() else {
        return Value::Object(serde_json::Map::new());
    };
    let settings_path = format!("{DOCUMENT_PATH_PREFIX}.settings");
    let settings_input = match fields.remove("settings") {
        Some(settings @ Value::Object(_)) => settings,
        Some(_) => {
            drift.push(SettingsDrift::ValueRejected {
                path: settings_path,
                reason: "settings должен быть объектом JSON".to_owned(),
            });
            Value::Object(serde_json::Map::new())
        }
        None => {
            drift.push(SettingsDrift::MissingDefaulted { path: settings_path });
            Value::Object(serde_json::Map::new())
        }
    };
    for key in fields.keys() {
        if !KNOWN_DOCUMENT_KEYS.contains(&key.as_str()) {
            drift.push(SettingsDrift::UnknownSkipped {
                path: format!("{DOCUMENT_PATH_PREFIX}.{key}"),
            });
        }
    }
    settings_input
}

/// Сравнивает форму входа с итоговыми настройками: ключ входа, которого нет в итоге, — неизвестный,
/// ключ итога, которого нет во входе, — недостающий. Спускается только туда, где с обеих сторон объекты:
/// отвергнутое значение (уже названное) и листья глубже не трогаются.
fn compare_shapes(path: &mut Vec<String>, input: &Value, effective: &Value, drift: &mut Vec<SettingsDrift>) {
    let (Value::Object(input_fields), Value::Object(effective_fields)) = (input, effective) else {
        return;
    };
    for (key, input_child) in input_fields {
        path.push(key.clone());
        match effective_fields.get(key) {
            Some(effective_child) => compare_shapes(path, input_child, effective_child, drift),
            None => drift.push(SettingsDrift::UnknownSkipped { path: join_path(path) }),
        }
        path.pop();
    }
    for key in effective_fields.keys().filter(|key| !input_fields.contains_key(*key)) {
        path.push(key.clone());
        drift.push(SettingsDrift::MissingDefaulted { path: join_path(path) });
        path.pop();
    }
}
