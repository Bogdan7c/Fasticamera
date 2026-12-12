//! Тесты группы «Debug»: тумблер журнала меняет снимок, переживает перезапуск, старый файл без группы читается.

use serde_json::json;
use settings_contract::{FlightRecorderSwitch, SettingChange};
use std::fs;

use super::{FILE_NAME, applied, open, read_json};
use crate::CURRENT_SCHEMA_VERSION;
use crate::LoadOutcome;
use crate::test_support::TempDir;

#[test]
fn flight_recorder_switch_is_applied_persisted_and_seen_after_reopen() {
    let dir = TempDir::new("flight-recorder-switch");
    {
        let opened = open(dir.path());
        assert_eq!(
            opened.store.snapshot().settings.debug.flight_recorder,
            FlightRecorderSwitch::Off,
            "по умолчанию журнал выключен"
        );
        let after = applied(
            opened
                .store
                .apply(SettingChange::FlightRecorder(FlightRecorderSwitch::On)),
        );
        assert_eq!(after.settings.debug.flight_recorder, FlightRecorderSwitch::On);
        assert_eq!(
            opened.store.snapshot().settings.debug.flight_recorder,
            FlightRecorderSwitch::On,
            "снимок хранилища тоже поменялся"
        );
    } // закрытие дописывает последнее
    assert_eq!(
        read_json(dir.path())["settings"]["debug"]["flight_recorder"],
        json!("on")
    );
    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.debug.flight_recorder,
        FlightRecorderSwitch::On,
        "тумблер пережил перезапуск (FR18)"
    );
}

#[test]
fn file_written_before_the_debug_group_reads_with_recorder_off() {
    let dir = TempDir::new("debug-old-file");
    // Файл текущей схемы без группы `debug`: схему не повышали, хватает `serde(default)`.
    let old_file = format!(
        r#"{{"schema_version":{CURRENT_SCHEMA_VERSION},"settings":{{"photo":{{"format":"jpeg"}}}},"imported":{{"legacy_white":true}}}}"#
    );
    fs::write(dir.path().join(FILE_NAME), old_file).expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let settings = opened.store.snapshot().settings.clone();
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::Off);
    assert_eq!(
        settings.photo.format,
        settings_contract::PhotoFormat::Jpeg,
        "остальное из файла не потеряно"
    );
}
