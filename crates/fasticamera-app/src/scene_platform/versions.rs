//! Часть сцены `versions` (`config-versions.json`): какой код и какие форматы снимали сцену (E138).
//!
//! Новых номеров версий нынешним алгоритмам НЕ придумываем (FR76: их всё равно перепишут): алгоритм определяет ревизия
//! сборки. Здесь только то, что уже существует: схема журнала, формат сцены, версия и раскладка долгой памяти
//! стабилизатора, раскладка отпечатка вида, схема файла настроек и формат их снимка, схемы профилей устройства.
//! Схемы профилей читаются из самих вшитых файлов (`schema` или `format` + `version`): так список не расходится с тем,
//! что реально лежит в сцене.

use frame_journal::JOURNAL_SCHEMA_VERSION;
use raw_series::scene::{ConfigPart, SCENE_FORMAT_VERSION};
use serde_json::{Map, Value, json};

use super::ConfigTextSource;
use crate::build_info::BuildInfo;
use crate::denoise_profiles::EmbeddedProfileText;

/// Слово `format` самой части: по нему читатель узнаёт документ и его версию.
pub const VERSIONS_DOCUMENT_FORMAT: &str = "fasticamera.scene-versions/1";

/// Схема профиля так, как она записана в его собственном тексте. `None` — файл не называет схему (или не JSON).
pub fn profile_schema_of(profile_text: &str) -> Option<String> {
    let document: Value = serde_json::from_str(profile_text).ok()?;
    if let Some(schema) = document.get("schema").and_then(Value::as_str) {
        return Some(schema.to_owned());
    }
    let format = document.get("format").and_then(Value::as_str)?;
    let version = document.get("version").and_then(Value::as_u64)?;
    Some(format!("{format}/{version}"))
}

/// Документ версий: `build` — ревизия сборки, остальное — существующие номера.
pub fn versions_document(build: &BuildInfo, profiles: &[EmbeddedProfileText]) -> Value {
    let mut profile_schemas = Map::new();
    for profile in profiles {
        profile_schemas.insert(
            profile.name.to_owned(),
            profile_schema_of(profile.json_text).map_or(Value::Null, Value::String),
        );
    }
    json!({
        "format": VERSIONS_DOCUMENT_FORMAT,
        "build": {
            "revision": build.git_revision,
            "crate_version": build.crate_version,
            "abi": build.abi,
            "debug_assertions": build.debug_assertions,
        },
        "journal_schema": JOURNAL_SCHEMA_VERSION,
        "scene_format": SCENE_FORMAT_VERSION,
        "stabilizer": {
            "algorithm_version": video_stabilization::ALGORITHM_VERSION,
            "long_memory_layout_version": video_stabilization::LONG_MEMORY_LAYOUT_VERSION,
        },
        "look": {
            "fingerprint_layout_version": look_contract::FINGERPRINT_LAYOUT_VERSION,
            "presets_file_schema_version": look_presets::CURRENT_SCHEMA_VERSION,
        },
        "settings": {
            "file_schema_version": app_config::CURRENT_SCHEMA_VERSION,
            "snapshot_format": app_config::SETTINGS_SNAPSHOT_FORMAT,
        },
        "profile_schemas": Value::Object(profile_schemas),
    })
}

/// Источник части `versions`: готовый текст (сборка не меняется за жизнь процесса).
pub fn versions_source(build: &BuildInfo, profiles: &[EmbeddedProfileText]) -> ConfigTextSource {
    ConfigTextSource::Text {
        part: ConfigPart::Versions,
        json_text: versions_document(build, profiles).to_string(),
    }
}

#[cfg(test)]
#[path = "versions_tests.rs"]
mod tests;
