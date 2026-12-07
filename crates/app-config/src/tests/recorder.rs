//! Тесты группы «Рекордер»: длина серии применяется, переживает перезапуск, старый файл без группы читается (DN18).

use serde_json::json;
use settings_contract::{SeriesLength, SettingChange};
use std::fs;

use super::{FILE_NAME, applied, open, read_json};
use crate::LoadOutcome;
use crate::test_support::TempDir;

#[test]
fn series_length_is_applied_persisted_and_seen_after_reopen() {
    let dir = TempDir::new("series-length");
    {
        let opened = open(dir.path());
        assert_eq!(
            opened.store.snapshot().settings.recorder.series_length,
            SeriesLength::ThreeSeconds
        );
        let after = applied(
            opened
                .store
                .apply(SettingChange::SeriesLength(SeriesLength::FiveSeconds)),
        );
        assert_eq!(after.settings.recorder.series_length, SeriesLength::FiveSeconds);
    } // закрытие дописывает последнее
    assert_eq!(
        read_json(dir.path())["settings"]["recorder"]["series_length"],
        json!("five_seconds")
    );
    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.recorder.series_length,
        SeriesLength::FiveSeconds
    );
}

#[test]
fn v1_file_written_before_the_recorder_group_reads_with_three_seconds() {
    let dir = TempDir::new("series-old-file");
    fs::write(
        dir.path().join(FILE_NAME),
        br#"{"schema_version":1,"settings":{"photo":{"format":"jpeg"}},"imported":{"legacy_white":true}}"#,
    )
    .expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: Some(1) });
    let settings = opened.store.snapshot().settings.clone();
    assert_eq!(settings.recorder.series_length, SeriesLength::ThreeSeconds);
    assert_eq!(
        settings.photo.format,
        settings_contract::PhotoFormat::Jpeg,
        "остальное из файла не потеряно"
    );
}
