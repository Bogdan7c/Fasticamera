//! Тесты части сцены `versions`: ревизия сборки и существующие номера, схемы профилей читаются из самих файлов.

use super::*;

fn build(revision: Option<&'static str>) -> BuildInfo {
    BuildInfo {
        crate_version: "9.9.9",
        git_revision: revision,
        abi: "arm64-v8a",
        debug_assertions: false,
    }
}

#[test]
fn the_document_carries_the_build_revision_and_the_existing_version_numbers() {
    let profiles = [EmbeddedProfileText {
        name: "demo",
        json_text: r#"{"schema":"demo.profile/3"}"#,
    }];

    let document = versions_document(&build(Some("abc1234-dirty")), &profiles);

    assert_eq!(document["format"], VERSIONS_DOCUMENT_FORMAT);
    assert_eq!(document["build"]["revision"], "abc1234-dirty");
    assert_eq!(document["build"]["crate_version"], "9.9.9");
    assert_eq!(document["journal_schema"], JOURNAL_SCHEMA_VERSION);
    assert_eq!(document["scene_format"], SCENE_FORMAT_VERSION);
    assert_eq!(
        document["stabilizer"]["algorithm_version"],
        video_stabilization::ALGORITHM_VERSION
    );
    assert_eq!(
        document["stabilizer"]["long_memory_layout_version"],
        video_stabilization::LONG_MEMORY_LAYOUT_VERSION
    );
    assert_eq!(
        document["look"]["fingerprint_layout_version"],
        look_contract::FINGERPRINT_LAYOUT_VERSION
    );
    assert_eq!(
        document["settings"]["file_schema_version"],
        app_config::CURRENT_SCHEMA_VERSION
    );
    assert_eq!(
        document["settings"]["snapshot_format"],
        app_config::SETTINGS_SNAPSHOT_FORMAT
    );
    assert_eq!(document["profile_schemas"]["demo"], "demo.profile/3");
}

#[test]
fn a_build_without_a_revision_says_so_with_null_instead_of_inventing_one() {
    let document = versions_document(&build(None), &[]);

    assert!(document["build"]["revision"].is_null());
}

#[test]
fn a_profile_schema_is_read_from_its_own_text_in_either_notation() {
    assert_eq!(profile_schema_of(r#"{"schema":"a.b/1"}"#).as_deref(), Some("a.b/1"));
    assert_eq!(
        profile_schema_of(r#"{"format":"x.y","version":2}"#).as_deref(),
        Some("x.y/2")
    );
    assert_eq!(
        profile_schema_of(r#"{"other":1}"#),
        None,
        "файл без схемы схему не получает"
    );
    assert_eq!(profile_schema_of("не JSON"), None);
}

#[test]
fn a_profile_that_names_no_schema_is_listed_with_null_not_dropped() {
    let profiles = [EmbeddedProfileText {
        name: "silent",
        json_text: "{}",
    }];

    let document = versions_document(&build(Some("r")), &profiles);

    assert!(
        document["profile_schemas"]
            .as_object()
            .is_some_and(|map| map.contains_key("silent"))
    );
    assert!(document["profile_schemas"]["silent"].is_null());
}

#[test]
fn the_source_is_a_ready_text_of_the_versions_part() {
    let source = versions_source(&build(Some("r1")), &[]);

    let ConfigTextSource::Text { part, json_text } = source else {
        panic!("источник — готовый текст");
    };
    assert_eq!(part, ConfigPart::Versions);
    let parsed: Value = serde_json::from_str(&json_text).expect("текст — JSON");
    assert_eq!(parsed["build"]["revision"], "r1");
}

#[test]
fn every_embedded_profile_of_the_app_names_its_schema() {
    // Охрана: вшитый профиль без схемы не попадал бы в версии осмысленно (порт не узнал бы формат профиля).
    let profiles = crate::denoise_profiles::embedded_profile_texts(&crate::device_config::DeviceConfig {
        make: Some("OnePlus".to_owned()),
        model: Some("CPH2447".to_owned()),
    });
    assert!(!profiles.is_empty(), "на OnePlus 11 есть вшитые профили");

    let document = versions_document(&build(Some("r")), &profiles);

    for profile in &profiles {
        assert!(
            document["profile_schemas"][profile.name].is_string(),
            "профиль {} не назвал схему: {}",
            profile.name,
            document["profile_schemas"]
        );
    }
}

#[test]
fn the_algorithm_versions_written_into_the_scene_are_read_back_by_the_same_type() {
    let text = versions_document(&build(Some("r")), &[]).to_string();

    let read = AlgorithmVersions::from_versions_document(&text).expect("документ читается");

    assert_eq!(read, Some(AlgorithmVersions::of_this_build()));
    let document: Value = serde_json::from_str(&text).expect("текст — JSON");
    assert_eq!(
        document["algorithms"]["stabilizer"],
        document["stabilizer"]["algorithm_version"]
    );
}

#[test]
fn a_scene_of_an_older_build_has_no_algorithm_versions_and_a_damaged_list_is_an_error() {
    let older = r#"{"format":"fasticamera.scene-versions/1","journal_schema":3}"#;
    assert_eq!(
        AlgorithmVersions::from_versions_document(older).expect("документ читается"),
        None
    );
    let damaged = r#"{"algorithms":{"denoise":1}}"#;
    assert!(
        AlgorithmVersions::from_versions_document(damaged).is_err(),
        "неполный список — не «номеров нет»"
    );
}
