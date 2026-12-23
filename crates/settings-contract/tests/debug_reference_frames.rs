//! Тумблер «Reference Frames» (FR124): умолчание, имя в файле, чтение старого файла и момент применения.
// Вспомогательные вызовы интеграционного теста вне #[test]: падение здесь и есть сообщение о провале.
#![allow(clippy::expect_used)]

use settings_contract::{AppSettings, ApplyMoment, RawSceneSwitch, ReferenceFramesSwitch, SettingChange, SettingItem};

#[test]
fn reference_frames_are_off_by_default_and_in_a_file_written_before_them() {
    assert_eq!(
        AppSettings::default().debug.reference_frames,
        ReferenceFramesSwitch::Off
    );
    let old_file = r#"{ "debug": { "raw_scene": "on" } }"#;
    let settings: AppSettings = serde_json::from_str(old_file).expect("старый файл должен читаться");
    assert_eq!(settings.debug.reference_frames, ReferenceFramesSwitch::Off);
    assert_eq!(settings.debug.raw_scene, RawSceneSwitch::On);
}

#[test]
fn the_reference_frames_switch_has_a_stable_json_name_and_applies_immediately() {
    let mut settings = AppSettings::default();
    settings.debug.reference_frames = ReferenceFramesSwitch::On;
    let value = serde_json::to_value(&settings).expect("сериализация настроек");
    // Это значение лежит в файле пользователя: менять его нельзя без миграции.
    assert_eq!(value["debug"]["reference_frames"], "on");
    let back: AppSettings = serde_json::from_value(value).expect("чтение настроек");
    assert!(back.debug.reference_frames.is_on());

    let change = SettingChange::DebugReferenceFrames(ReferenceFramesSwitch::On);
    assert_eq!(change.item(), SettingItem::DebugReferenceFrames);
    assert_eq!(
        SettingItem::DebugReferenceFrames.apply_moment(),
        ApplyMoment::Immediately
    );
}
