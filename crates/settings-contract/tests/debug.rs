//! Группа «Debug»: умолчание, стабильное имя в JSON, момент применения, чтение старого файла без группы.
// Вспомогательные вызовы интеграционного теста вне #[test]: падение здесь и есть сообщение о провале.
#![allow(clippy::expect_used)]

use settings_contract::{AppSettings, ApplyMoment, FlightRecorderSwitch, SettingChange, SettingItem};

#[test]
fn flight_recorder_is_off_by_default() {
    let settings = AppSettings::default();
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::Off);
    assert!(!settings.debug.flight_recorder.is_on());
    assert!(FlightRecorderSwitch::On.is_on());
}

#[test]
fn flight_recorder_has_stable_json_name_and_round_trips() {
    let mut settings = AppSettings::default();
    settings.debug.flight_recorder = FlightRecorderSwitch::On;

    let value = serde_json::to_value(&settings).expect("сериализация настроек");
    // Имя группы и значения лежат в файле пользователя: менять их нельзя без миграции.
    assert_eq!(value["debug"]["flight_recorder"], "on");

    let back: AppSettings = serde_json::from_value(value).expect("чтение настроек");
    assert_eq!(back, settings);
    assert_eq!(back.debug.flight_recorder, FlightRecorderSwitch::On);
}

#[test]
fn old_settings_file_without_debug_group_reads_with_default() {
    // Файл, записанный до появления группы: другие группы есть, `debug` нет.
    let old_file = r#"{ "feedback": { "haptics": "off" } }"#;
    let settings: AppSettings = serde_json::from_str(old_file).expect("старый файл должен читаться");
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::Off);
    assert_eq!(
        settings.feedback.haptics,
        settings_contract::Haptics::Off,
        "остальное прочитано как было"
    );
}

#[test]
fn flight_recorder_change_names_its_item_and_applies_immediately() {
    let change = SettingChange::FlightRecorder(FlightRecorderSwitch::On);
    assert_eq!(change.item(), SettingItem::FlightRecorder);
    // Смену во время записи откладывает владелец журнала, а не настройки.
    assert_eq!(SettingItem::FlightRecorder.apply_moment(), ApplyMoment::Immediately);
}
