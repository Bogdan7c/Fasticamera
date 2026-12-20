//! Тумблер «Pause Preview»: умолчание, имя в файле, чтение старого файла, момент применения (FR106).
// Вспомогательные вызовы интеграционного теста вне #[test]: падение здесь и есть сообщение о провале.
#![allow(clippy::expect_used)]

use settings_contract::{
    AppSettings, ApplyMoment, DebugSettings, FlightRecorderSwitch, PAUSE_PREVIEW_DEFAULT, PausePreviewSwitch,
    SettingChange, SettingItem,
};

#[test]
fn pausing_the_preview_is_on_by_default_and_the_default_has_one_source() {
    assert_eq!(
        PAUSE_PREVIEW_DEFAULT,
        PausePreviewSwitch::On,
        "решение владельца: по умолчанию включено"
    );
    assert_eq!(PausePreviewSwitch::default(), PAUSE_PREVIEW_DEFAULT);
    assert_eq!(AppSettings::default().debug.pause_preview, PAUSE_PREVIEW_DEFAULT);
    assert!(PausePreviewSwitch::On.is_on());
    assert!(!PausePreviewSwitch::Off.is_on());
}

#[test]
fn the_switch_has_a_stable_json_name_and_round_trips() {
    for (chosen, name) in [(PausePreviewSwitch::Off, "off"), (PausePreviewSwitch::On, "on")] {
        let mut settings = AppSettings::default();
        settings.debug.pause_preview = chosen;
        let value = serde_json::to_value(&settings).expect("сериализация настроек");
        // Это значение лежит в файле пользователя: менять его нельзя без миграции.
        assert_eq!(value["debug"]["pause_preview"], name);
        let back: AppSettings = serde_json::from_value(value).expect("чтение настроек");
        assert_eq!(back.debug.pause_preview, chosen);
    }
    assert!(serde_json::from_str::<AppSettings>(r#"{ "debug": { "pause_preview": "maybe" } }"#).is_err());
}

#[test]
fn a_debug_group_written_before_the_switch_reads_with_the_default_and_keeps_the_rest() {
    let old_file = r#"{ "debug": { "flight_recorder": "on", "raw_scene": "on", "summary_grid": 8 } }"#;
    let settings: AppSettings = serde_json::from_str(old_file).expect("старый файл должен читаться");
    assert_eq!(
        settings.debug.pause_preview,
        PausePreviewSwitch::On,
        "нет поля — умолчание «включено»"
    );
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::On);
    assert_eq!(settings.debug.summary_grid.side(), 8);
}

#[test]
fn the_change_names_its_item_and_applies_immediately() {
    let change = SettingChange::DebugPausePreview(PausePreviewSwitch::Off);
    assert_eq!(change.item(), SettingItem::DebugPausePreview);
    assert_eq!(SettingItem::DebugPausePreview.apply_moment(), ApplyMoment::Immediately);
}

#[test]
fn the_switch_alone_never_asks_for_the_debug_badge() {
    let settings = DebugSettings {
        pause_preview: PausePreviewSwitch::On,
        ..DebugSettings::default()
    };
    assert!(
        !settings.shows_debug_badge(),
        "значок решают журнал и сцена, а не пауза"
    );
}
