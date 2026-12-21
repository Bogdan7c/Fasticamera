//! Части конфигурации сцены: что записано, то читается; закрытая сцена сверяет сумму, оборванная сбоем отдаёт
//! байты с честной пометкой «не сверено» (E81, E138), а часть `versions` читается как остальные.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod scene_support;

use std::path::Path;

use common::TestDir;
use raw_series::scene::{ConfigPart, ProfileName, SceneReadError, SceneReader, SceneWriter, SealCheck};
use scene_support::*;

/// Содержимое части `versions` для тестов: формат ему не важен, важны только байты.
const VERSIONS_TEXT: &str = "{\"build_revision\":\"abc123\",\"journal_schema\":3}\n";

fn writer_with_one_frame(scene: &Path) -> SceneWriter {
    let mut writer = open_main(scene);
    write_plain(&mut writer, MAIN, 0..1);
    writer
}

fn noise_profile() -> ConfigPart {
    ConfigPart::DeviceProfile {
        name: ProfileName::new("noise").unwrap(),
    }
}

#[test]
fn versions_part_is_sealed_in_the_manifest_and_read_back_verified_byte_for_byte() {
    let dir = TestDir::new("scene-config-versions");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    writer.store_config(ConfigPart::Versions, VERSIONS_TEXT).unwrap();
    finish_stopped(writer, &scene);

    // Файл назван по общему правилу `config-{часть}.json`, и в нём ровно то, что отдало приложение.
    assert_eq!(
        std::fs::read(scene.join("config-versions.json")).unwrap(),
        VERSIONS_TEXT.as_bytes()
    );
    let reader = open_reader(&scene);
    let text = reader
        .config_text(&ConfigPart::Versions)
        .unwrap()
        .expect("часть записана");
    assert_eq!(text.bytes, VERSIONS_TEXT.as_bytes());
    assert_eq!(text.check, SealCheck::Verified);
    assert_eq!(
        reader.config(&ConfigPart::Versions).unwrap().as_deref(),
        Some(VERSIONS_TEXT.as_bytes())
    );
    // Запечатана в манифесте: и перечислена среди частей, и среди файлов с суммой.
    let manifest = manifest_json(&scene);
    assert_eq!(manifest["config"][0]["part"], serde_json::json!({"part": "versions"}));
    assert_eq!(manifest["config"][0]["file_name"], "config-versions.json");
    let sealed: Vec<&str> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|seal| seal["name"].as_str())
        .collect();
    assert!(sealed.contains(&"config-versions.json"), "{sealed:?}");
}

#[test]
fn versions_part_can_be_stored_only_once_and_only_as_json() {
    let dir = TestDir::new("scene-config-versions-rules");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    writer.store_config(ConfigPart::Versions, VERSIONS_TEXT).unwrap();
    assert!(matches!(
        writer.store_config(ConfigPart::Versions, "{}"),
        Err(raw_series::scene::SceneWriteError::ConfigAlreadyStored {
            part: ConfigPart::Versions
        })
    ));
    let mut other = writer_with_one_frame(&dir.path().join("other"));
    assert!(matches!(
        other.store_config(ConfigPart::Versions, "не json"),
        Err(raw_series::scene::SceneWriteError::ConfigNotJson {
            part: ConfigPart::Versions,
            ..
        })
    ));
}

#[test]
fn closed_scene_without_versions_reads_it_as_absent_not_as_an_error() {
    let dir = TestDir::new("scene-config-no-versions");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    writer.store_config(ConfigPart::Look, "{}").unwrap();
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    assert_eq!(reader.config_text(&ConfigPart::Versions).unwrap(), None);
    assert_eq!(reader.config(&ConfigPart::Versions).unwrap(), None);
    // Остальные части на месте: отсутствие одной другим не мешает.
    assert!(reader.config_text(&ConfigPart::Look).unwrap().is_some());
}

#[test]
fn old_scene_from_the_repository_fixture_has_no_versions_part() {
    // Эталон снят до появления части `versions`: он обязан читаться, часть — «нет».
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2_scene");
    let reader = SceneReader::open(&fixture).expect("эталон читается");
    assert_eq!(reader.config_text(&ConfigPart::Versions).unwrap(), None);
    assert_eq!(reader.config(&ConfigPart::Versions).unwrap(), None);
}

#[test]
fn closed_scene_config_is_verified_and_a_changed_byte_is_refused() {
    let dir = TestDir::new("scene-config-damaged");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    writer.store_config(ConfigPart::Versions, VERSIONS_TEXT).unwrap();
    finish_stopped(writer, &scene);
    let reader = open_reader(&scene);
    assert_eq!(
        reader.config_text(&ConfigPart::Versions).unwrap().unwrap().check,
        SealCheck::Verified
    );

    // Один байт подменён, длина та же: отличить может только сумма.
    let file = scene.join("config-versions.json");
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[3] ^= 0x01;
    std::fs::write(&file, bytes).unwrap();
    assert!(matches!(
        reader.config_text(&ConfigPart::Versions),
        Err(SceneReadError::Damaged { .. })
    ));
    assert!(matches!(
        reader.config(&ConfigPart::Versions),
        Err(SceneReadError::Damaged { .. })
    ));
}

#[test]
fn unclosed_scene_gives_every_stored_part_marked_as_not_sealed_and_names_absent_ones_none() {
    let dir = TestDir::new("scene-config-unclosed");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    let saved = [
        (ConfigPart::AppSettings, "{ \"fps\" :  60 }\n"),
        (ConfigPart::Versions, VERSIONS_TEXT),
        (noise_profile(), "{\"scale\":1.5e-4}"),
    ];
    for (part, text) in &saved {
        writer.store_config(part.clone(), text).unwrap();
    }
    // Чужие файлы с похожими именами частями не считаются.
    std::fs::write(scene.join("config-unknown.json"), "{}").unwrap();
    std::fs::write(scene.join("config-versions.json.bak"), "{}").unwrap();
    std::fs::write(scene.join("config-device-profile-Bad.json"), "{}").unwrap();
    // Сцену оборвал сбой: писатель брошен без закрытия, итогового манифеста нет.
    let reader = open_reader(&scene);
    drop(writer);

    for (part, text) in &saved {
        let found = reader
            .config_text(part)
            .unwrap()
            .unwrap_or_else(|| panic!("часть «{part}» на диске, а читатель её не нашёл"));
        assert_eq!(found.bytes, text.as_bytes(), "{part}");
        assert_eq!(found.check, SealCheck::NotSealedSceneUnclosed, "{part}");
        // Прежний `config()` проверенных байт не имеет и не выдаёт непроверенные молча.
        assert!(
            matches!(reader.config(part), Err(SceneReadError::NotSealed { .. })),
            "{part}"
        );
    }
    for absent in [ConfigPart::Look, ConfigPart::White, ConfigPart::LaunchConfig] {
        assert_eq!(reader.config_text(&absent).unwrap(), None, "{absent}");
        assert_eq!(reader.config(&absent).unwrap(), None, "{absent}");
    }
    // Список частей — по порядку имён файлов, без чужих файлов.
    let listed: Vec<String> = reader
        .facts()
        .config
        .iter()
        .map(|stored| stored.file_name.clone())
        .collect();
    assert_eq!(
        listed,
        [
            "config-app-settings.json",
            "config-device-profile-noise.json",
            "config-versions.json"
        ]
    );
}

#[test]
fn unclosed_scene_refuses_a_config_file_cut_in_the_middle_of_writing() {
    let dir = TestDir::new("scene-config-unclosed-cut");
    let scene = dir.path().join("scene");
    let mut writer = writer_with_one_frame(&scene);
    writer.store_config(ConfigPart::Versions, VERSIONS_TEXT).unwrap();
    drop(writer);
    // Печати нет, но обрезанный JSON отличим и без неё: такой текст не отдаётся как вход.
    let file = scene.join("config-versions.json");
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();

    let reader = open_reader(&scene);
    assert!(matches!(
        reader.config_text(&ConfigPart::Versions),
        Err(SceneReadError::Damaged { .. })
    ));
}
