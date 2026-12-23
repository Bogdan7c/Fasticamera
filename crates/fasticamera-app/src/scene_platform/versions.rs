//! Часть сцены `versions` (`config-versions.json`): какой код и какие форматы снимали сцену (E138).
//!
//! Ревизия сборки различает алгоритмы, но не говорит, какие из них несравнимы. Поэтому системы, чей повтор зависит от
//! чисел, называют номер своей версии ([`AlgorithmVersions`], sim-11): сверка сцены с прогоном при несовпадении
//! отказывает, а не выдаёт ложное расхождение. Фокус вендорский — номера у него нет. Кроме них здесь: схема журнала,
//! формат сцены, версия и раскладка долгой памяти стабилизатора, раскладка отпечатка вида, схема файла настроек и формат их снимка, схемы профилей устройства.
//! Схемы профилей читаются из самих вшитых файлов (`schema` или `format` + `version`): так список не расходится с тем,
//! что реально лежит в сцене.

use frame_journal::JOURNAL_SCHEMA_VERSION;
use raw_series::scene::{ConfigPart, SCENE_FORMAT_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::ConfigTextSource;
use crate::build_info::BuildInfo;
use crate::denoise_profiles::EmbeddedProfileText;

/// Слово `format` самой части: по нему читатель узнаёт документ и его версию.
pub const VERSIONS_DOCUMENT_FORMAT: &str = "fasticamera.scene-versions/1";

/// Поле документа версий с номерами алгоритмов.
const ALGORITHMS_FIELD: &str = "algorithms";

/// Номера версий алгоритмов, от чисел которых зависит повтор сцены. Один тип и для записи в сцену, и для сверки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlgorithmVersions {
    /// Шумодав: решения и совмещение.
    pub denoise: u32,
    pub auto_exposure: u32,
    pub white: u32,
    pub zoom_plan: u32,
    /// Параметры обработки кадра и математика ISP.
    pub isp_params: u32,
    pub stabilizer: u32,
}

impl AlgorithmVersions {
    /// Номера этой сборки: каждый объявлен рядом со своим алгоритмом.
    pub fn of_this_build() -> Self {
        Self {
            denoise: denoise_model::ALGORITHM_VERSION,
            auto_exposure: scene_estimation::exposure::ALGORITHM_VERSION,
            white: camera_core::engine::WHITE_ALGORITHM_VERSION,
            zoom_plan: render_loop::video_zoom_plan::ALGORITHM_VERSION,
            isp_params: isp_model::params::ALGORITHM_VERSION,
            stabilizer: video_stabilization::ALGORITHM_VERSION,
        }
    }

    /// Номера из текста `config-versions.json`. `Ok(None)` — сцену сняла сборка, которая их ещё не писала (сравнивать
    /// не с чем — это не то же, что «совпали»).
    pub fn from_versions_document(json_text: &str) -> Result<Option<Self>, serde_json::Error> {
        let document: Value = serde_json::from_str(json_text)?;
        document.get(ALGORITHMS_FIELD).map(Self::deserialize).transpose()
    }
}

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
    let mut document = json!({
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
    });
    document[ALGORITHMS_FIELD] = json!(AlgorithmVersions::of_this_build());
    document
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
