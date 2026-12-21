//! Снимок настроек для части сцены `app-settings`: действующие настройки у их владельца (E137).
//!
//! Раньше в сцену клали копию файла `settings.json` с диска. Файл хранит ВЫБОР человека и отстаёт от живого состояния
//! (запись отложена), а закрепы запуска (`--raw-scene`, `--metering-period`, `--pause-preview`) в него не попадают.
//! Теперь снимок берётся у владельца значений ([`SettingsStore`]) в момент старта сцены, закрепы применены, их имена
//! названы. Старые сцены (там копия файла) по-прежнему разворачиваются читателем (`app_config::unfold_settings_snapshot`).

use app_config::{SettingsStore, settings_snapshot_text};
use raw_series::scene::ConfigPart;

use super::ConfigTextSource;
use crate::input_journal::EffectiveSettings;

const LOG_TARGET: &str = "fasticamera::scene_platform";

/// Текст снимка действующих настроек; `None` — настройки не превратились в JSON (причина в логе, сцена идёт без части).
pub fn effective_settings_snapshot_text(store: &SettingsStore) -> Option<String> {
    let effective = EffectiveSettings::of(&store.snapshot().settings, &store.launch_pins());
    match settings_snapshot_text(&effective.settings, &effective.pinned) {
        Ok(text) => Some(text),
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, %error, "настройки не превратились в снимок: сцена без части app-settings");
            None
        }
    }
}

/// Источник части `app-settings`: снимок строится в момент старта сцены, а не при сборке приложения.
pub fn settings_snapshot_source(store: SettingsStore) -> ConfigTextSource {
    ConfigTextSource::Provider {
        part: ConfigPart::AppSettings,
        build: Box::new(move || effective_settings_snapshot_text(&store)),
    }
}

#[cfg(test)]
#[path = "settings_snapshot_tests.rs"]
mod tests;
