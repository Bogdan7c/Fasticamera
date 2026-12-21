//! Какие части конфигурации сохраняет сцена и откуда каждая берётся (sim-05, E137, E138).
//!
//! Раньше список собирал Android-код сборки (`scene_wiring`), и на ПК его нечем было проверить. Теперь сборка списка
//! живёт здесь и берёт только готовые значения (владельца настроек, текст конфига запуска, ручку вида, ревизию сборки,
//! паспорт устройства); из процесса Android в `scene_wiring` остаётся лишь чтение текста конфига запуска.

use std::path::PathBuf;

use app_config::SettingsStore;
use raw_series::scene::ConfigPart;

use super::{ConfigTextSource, look_snapshot_text, settings_snapshot_source, versions_source};
use crate::build_info::BuildInfo;
use crate::denoise_profiles::{EmbeddedProfileText, embedded_profile_texts};
use crate::device_config::DeviceConfig;
use crate::lens_shading_profile::embedded_lens_shading_profile_text;
use crate::look_service::LookHandle;

const LOG_TARGET: &str = "fasticamera::scene_platform";

/// Всё, из чего складывается список частей конфигурации сцены.
pub struct SceneConfigInputs<'a> {
    /// Владелец настроек: снимок берётся у него в момент старта сцены.
    pub settings_store: &'a SettingsStore,
    /// Текст конфига запуска; `None` — неизвестен (сцена идёт без этой части, в логе предупреждение).
    pub launch_config_text: Option<&'a str>,
    /// Владелец вида картинки: рецепт берётся у него в момент старта сцены.
    pub look: &'a LookHandle,
    /// Файл пресетов вида на диске приложения.
    pub presets_file: PathBuf,
    /// Сборка, которая снимает сцену.
    pub build: &'a BuildInfo,
    /// Устройство: от него зависит, какие вшитые профили применяются.
    pub device: &'a DeviceConfig,
}

/// Вшитые профили устройства, которые приложение ПРИМЕНЯЕТ на этом устройстве: шумодав, шум, движение и
/// виньетирование. Сцена и часть `versions` берут один и тот же список, поэтому они не расходятся.
pub fn applied_profile_texts(device: &DeviceConfig) -> Vec<EmbeddedProfileText> {
    let mut profiles = embedded_profile_texts(device);
    profiles.extend(embedded_lens_shading_profile_text(device));
    profiles
}

/// Части конфигурации сцены: действующие настройки, конфиг запуска, вид, версии и профили устройства.
pub fn scene_config_sources(inputs: SceneConfigInputs<'_>) -> Vec<ConfigTextSource> {
    // Настройки — снимок у владельца в момент старта сцены (E137), а не копия файла `settings.json`.
    let mut sources = vec![settings_snapshot_source(inputs.settings_store.clone())];
    match inputs.launch_config_text {
        Some(text) => sources.push(ConfigTextSource::Text {
            part: ConfigPart::LaunchConfig,
            json_text: text.to_owned(),
        }),
        None => tracing::warn!(target: LOG_TARGET, "текст конфига запуска неизвестен: сцена без него"),
    }
    let look = inputs.look.clone();
    let presets_file = inputs.presets_file;
    sources.push(ConfigTextSource::Provider {
        part: ConfigPart::Look,
        build: Box::new(move || look_snapshot_text(&look.active_recipe(), &presets_file)),
    });
    let profiles = applied_profile_texts(inputs.device);
    sources.push(versions_source(inputs.build, &profiles));
    sources.extend(ConfigTextSource::device_profiles(&profiles));
    sources
}

#[cfg(test)]
#[path = "config_sources_tests.rs"]
mod tests;
