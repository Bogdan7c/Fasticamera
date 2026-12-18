//! Тумблер «RAW Scene»: умолчание, имя в файле, чтение старого файла, момент применения и значок «Debug».
// Вспомогательные вызовы интеграционного теста вне #[test]: падение здесь и есть сообщение о провале.
#![allow(clippy::expect_used)]

use settings_contract::{
    AppSettings, ApplyMoment, DebugSettings, FlightRecorderSwitch, RawSceneSwitch, SettingChange, SettingItem,
};

#[test]
fn the_raw_scene_is_off_by_default_so_video_records_as_usual() {
    let settings = AppSettings::default();
    assert_eq!(settings.debug.raw_scene, RawSceneSwitch::Off);
    assert!(!settings.debug.raw_scene.is_on());
    assert!(RawSceneSwitch::On.is_on());
}

#[test]
fn the_raw_scene_has_a_stable_json_name_and_round_trips() {
    let mut settings = AppSettings::default();
    settings.debug.raw_scene = RawSceneSwitch::On;
    let value = serde_json::to_value(&settings).expect("сериализация настроек");
    // Это значение лежит в файле пользователя: менять его нельзя без миграции.
    assert_eq!(value["debug"]["raw_scene"], "on");
    let back: AppSettings = serde_json::from_value(value).expect("чтение настроек");
    assert_eq!(back.debug.raw_scene, RawSceneSwitch::On);
    assert!(serde_json::from_str::<AppSettings>(r#"{ "debug": { "raw_scene": "maybe" } }"#).is_err());
}

#[test]
fn a_debug_group_written_before_the_raw_scene_reads_with_it_off_and_keeps_the_rest() {
    let old_file = r#"{ "debug": { "flight_recorder": "on", "summary_grid": 8 } }"#;
    let settings: AppSettings = serde_json::from_str(old_file).expect("старый файл должен читаться");
    assert_eq!(settings.debug.raw_scene, RawSceneSwitch::Off);
    assert_eq!(settings.debug.flight_recorder, FlightRecorderSwitch::On);
    assert_eq!(settings.debug.summary_grid.side(), 8);
}

#[test]
fn the_raw_scene_change_names_its_item_and_applies_immediately() {
    let change = SettingChange::DebugRawScene(RawSceneSwitch::On);
    assert_eq!(change.item(), SettingItem::DebugRawScene);
    assert_eq!(SettingItem::DebugRawScene.apply_moment(), ApplyMoment::Immediately);
}

#[test]
fn the_debug_badge_is_wanted_when_the_journal_or_the_scene_is_on() {
    let combinations = [
        (FlightRecorderSwitch::Off, RawSceneSwitch::Off, false),
        (FlightRecorderSwitch::On, RawSceneSwitch::Off, true),
        (FlightRecorderSwitch::Off, RawSceneSwitch::On, true),
        (FlightRecorderSwitch::On, RawSceneSwitch::On, true),
    ];
    for (flight_recorder, raw_scene, expected) in combinations {
        let settings = DebugSettings {
            flight_recorder,
            raw_scene,
            ..DebugSettings::default()
        };
        assert_eq!(
            settings.shows_debug_badge(),
            expected,
            "журнал {flight_recorder:?}, сцена {raw_scene:?}"
        );
    }
}

#[test]
fn switching_the_journal_with_with_recorder_keeps_the_scene_switch() {
    let scene_on = DebugSettings {
        raw_scene: RawSceneSwitch::On,
        ..DebugSettings::default()
    };
    let after = scene_on.with_recorder(FlightRecorderSwitch::On);
    assert_eq!(after.raw_scene, RawSceneSwitch::On, "чужой тумблер не тронут");
    assert_eq!(after.flight_recorder, FlightRecorderSwitch::On);
}
