//! Удалённая группа «Рекордер» (FR88): файл владельца, записанный до удаления, читается целиком и без карантина.

use serde_json::json;
use settings_contract::PhotoFormat;
use std::fs;

use super::{FILE_NAME, applied, files_with, open, read_json};
use crate::test_support::TempDir;
use crate::{CURRENT_SCHEMA_VERSION, LoadOutcome, QUARANTINE_FILE_MARKER};

/// Файл текущей схемы, как его писала сборка до удаления: группа `recorder` лежит рядом с остальными.
fn file_with_the_removed_recorder_group() -> String {
    format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"photo":{{"format":"jpeg"}},"recorder":{{"series_length":"five_seconds"}}}},"imported":{{"legacy_white":true}}}}"#
    )
}

#[test]
fn a_file_with_the_removed_recorder_group_loads_without_quarantine_and_keeps_other_settings() {
    let dir = TempDir::new("removed-recorder-load");
    fs::write(dir.path().join(FILE_NAME), file_with_the_removed_recorder_group()).expect("запись");

    let opened = open(dir.path());

    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    assert_eq!(
        opened.store.snapshot().settings.photo.format,
        PhotoFormat::Jpeg,
        "остальные настройки владельца не потеряны"
    );
    assert!(
        files_with(dir.path(), QUARANTINE_FILE_MARKER).is_empty(),
        "файл не ушёл в карантин"
    );
}

#[test]
fn the_removed_recorder_group_is_gone_from_the_file_after_the_next_save() {
    let dir = TempDir::new("removed-recorder-save");
    fs::write(dir.path().join(FILE_NAME), file_with_the_removed_recorder_group()).expect("запись");
    {
        let opened = open(dir.path());
        applied(
            opened
                .store
                .apply(settings_contract::SettingChange::PhotoFormat(PhotoFormat::Heif)),
        );
    } // закрытие дописывает последнее

    let written = read_json(dir.path());
    assert_eq!(written["settings"]["photo"]["format"], json!("heif"));
    assert!(
        written["settings"].get("recorder").is_none(),
        "сохранение больше не пишет удалённую группу"
    );
}
