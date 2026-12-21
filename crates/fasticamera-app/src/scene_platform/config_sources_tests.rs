//! Тесты того, что сцена сохраняет о конфигурации: части и их содержимое для настоящей конфигурации приложения.

use std::collections::BTreeMap;

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig};
use raw_series::scene::ConfigPart;

use super::*;
use crate::flight_recorder::test_support::TempDirectory;
use crate::look_service::LookHandle;
use crate::look_test_support::{StubPersistence, handle_with};
use crate::runtime_config::RuntimeConfig;

fn config_for(device_json: &str) -> RuntimeConfig {
    RuntimeConfig::from_json(&format!(
        r#"{{"build_type":"debug","log_filter":"info","device":{device_json}}}"#
    ))
    .expect("конфиг верен")
}

fn store_in(directory: &TempDirectory) -> SettingsStore {
    let config = StoreConfig {
        launch_pins: LaunchPins::default(),
        ..StoreConfig::default()
    };
    SettingsStore::open(directory.path(), &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store
}

fn sources_for(
    config: &RuntimeConfig,
    app_directory: &std::path::Path,
    look: &LookHandle,
    store: &SettingsStore,
    launch_config_text: Option<&str>,
) -> Vec<ConfigTextSource> {
    scene_config_sources(SceneConfigInputs {
        settings_store: store,
        launch_config_text,
        look,
        presets_file: app_directory.join("look-presets.json"),
        build: &BuildInfo::current(),
        device: config.device(),
    })
}

/// Тексты частей, как их увидит сцена: имя части → текст. Источник без текста в словарь не попадает.
fn texts_of(sources: &[ConfigTextSource]) -> BTreeMap<String, String> {
    sources
        .iter()
        .filter_map(|source| match source {
            ConfigTextSource::Text { part, json_text } => Some((part_name(part), json_text.clone())),
            ConfigTextSource::Provider { part, build } => build().map(|text| (part_name(part), text)),
            ConfigTextSource::File { part, path } => {
                std::fs::read_to_string(path).ok().map(|text| (part_name(part), text))
            }
        })
        .collect()
}

fn part_name(part: &ConfigPart) -> String {
    format!("{part:?}")
}

#[test]
fn the_scene_keeps_effective_settings_versions_and_every_applied_profile_of_the_oneplus() {
    let settings_directory = TempDirectory::new("wiring-settings");
    let app_directory = TempDirectory::new("wiring-app");
    let store = store_in(&settings_directory);
    let look = handle_with(StubPersistence::accepting());
    let config = config_for(r#"{"make":"OnePlus","model":"CPH2447"}"#);

    let sources = sources_for(
        &config,
        app_directory.path(),
        &look,
        &store,
        Some(r#"{\"launch\":true}"#),
    );
    let texts = texts_of(&sources);

    let settings_text = texts.get("AppSettings").expect("снимок настроек в сцене");
    let unfolded = app_config::unfold_settings_snapshot(settings_text).expect("снимок разворачивается");
    assert!(unfolded.drift.is_empty(), "{:?}", unfolded.drift);
    assert_eq!(unfolded.settings, store.snapshot().settings);
    let versions: serde_json::Value =
        serde_json::from_str(texts.get("Versions").expect("версии в сцене")).expect("версии — JSON");
    let profile_names: Vec<&str> = texts
        .keys()
        .filter(|name| name.starts_with("DeviceProfile"))
        .map(String::as_str)
        .collect();
    assert!(
        texts.contains_key("LaunchConfig"),
        "конфиг запуска в сцене: {:?}",
        texts.keys().collect::<Vec<_>>()
    );
    assert!(
        profile_names.iter().any(|name| name.contains("lens-shading")),
        "профиль виньетирования в сцене: {profile_names:?}"
    );
    // Список схем в версиях — тот же список, что лежит в сцене: по профилю на запись.
    assert_eq!(
        versions["profile_schemas"].as_object().map(|map| map.len()),
        Some(profile_names.len()),
        "версии и профили сцены берут один список"
    );
}

#[test]
fn a_foreign_phone_gets_no_lens_shading_profile_in_the_scene() {
    let settings_directory = TempDirectory::new("wiring-foreign-settings");
    let app_directory = TempDirectory::new("wiring-foreign-app");
    let store = store_in(&settings_directory);
    let look = handle_with(StubPersistence::accepting());
    let config = config_for(r#"{"make":"Google","model":"Pixel 9"}"#);

    let texts = texts_of(&sources_for(
        &config,
        app_directory.path(),
        &look,
        &store,
        Some(r#"{\"launch\":true}"#),
    ));

    assert!(
        !texts.keys().any(|name| name.contains("lens-shading")),
        "чужому телефону калибровку виньетирования не кладём: {:?}",
        texts.keys().collect::<Vec<_>>()
    );
    let versions: serde_json::Value = serde_json::from_str(texts.get("Versions").expect("версии")).expect("JSON");
    assert!(versions["profile_schemas"].get("lens-shading").is_none());
}
