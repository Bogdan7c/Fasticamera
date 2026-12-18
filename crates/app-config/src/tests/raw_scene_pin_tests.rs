//! Закреп запуска тумблера «RAW Scene» (sim-04): сильнее выбора человека, подменяет только `raw_scene`, не попадает
//! в снимок и в `settings.json`, читается из конфига запуска, неверное значение отвергается с именем поля.

use serde_json::json;
use settings_contract::{DebugSettings, FlightRecorderSwitch, RawSceneSwitch, SettingChange};
use std::fs;

use super::{applied, fast_config, open, read_json};
use crate::test_support::TempDir;
use crate::{LaunchPins, LegacyWhiteChoices, LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};

fn pins_of(raw_scene: Option<RawSceneSwitch>) -> LaunchPins {
    LaunchPins {
        raw_scene,
        ..LaunchPins::default()
    }
}

#[test]
fn a_pin_beats_the_chosen_switch_in_both_directions_and_no_pin_leaves_the_choice() {
    for chosen in [RawSceneSwitch::Off, RawSceneSwitch::On] {
        assert_eq!(
            pins_of(None).raw_scene_over(chosen),
            chosen,
            "без закрепа решает настройка"
        );
    }
    for pinned in [RawSceneSwitch::Off, RawSceneSwitch::On] {
        for chosen in [RawSceneSwitch::Off, RawSceneSwitch::On] {
            assert_eq!(
                pins_of(Some(pinned)).raw_scene_over(chosen),
                pinned,
                "закреп {pinned:?} сильнее выбора {chosen:?}"
            );
        }
    }
}

#[test]
fn debug_over_replaces_only_the_raw_scene_field_of_the_group() {
    let chosen = DebugSettings {
        flight_recorder: FlightRecorderSwitch::On,
        raw_scene: RawSceneSwitch::Off,
        ..DebugSettings::default()
    };
    let pinned_on = pins_of(Some(RawSceneSwitch::On)).debug_over(chosen);
    assert_eq!(pinned_on.raw_scene, RawSceneSwitch::On);
    assert_eq!(
        DebugSettings {
            raw_scene: RawSceneSwitch::Off,
            ..pinned_on
        },
        chosen,
        "журнал, слои и сетки остались выбором человека"
    );
    assert_eq!(
        pins_of(None).debug_over(chosen),
        chosen,
        "без закрепа группа возвращается как есть"
    );
    let hidden = pins_of(Some(RawSceneSwitch::Off)).debug_over(DebugSettings {
        raw_scene: RawSceneSwitch::On,
        ..chosen
    });
    assert_eq!(
        hidden.raw_scene,
        RawSceneSwitch::Off,
        "закреп off прячет включённый тумблер"
    );
    assert_eq!(hidden.flight_recorder, FlightRecorderSwitch::On);
}

#[test]
fn the_pin_never_reaches_the_snapshot_or_the_file() {
    let dir = TempDir::new("raw-scene-pin");
    let pinned = StoreConfig {
        launch_pins: pins_of(Some(RawSceneSwitch::On)),
        ..fast_config()
    };
    {
        let opened = SettingsStore::open(
            dir.path(),
            &pinned,
            LegacyWhiteSource::Available(LegacyWhiteChoices::default()),
        )
        .expect("конфиг верен");
        let store = opened.store;
        let chosen = store.snapshot().settings.debug.raw_scene;
        assert_eq!(chosen, RawSceneSwitch::Off, "снимок хранит выбор человека");
        assert_eq!(store.launch_pins().raw_scene_over(chosen), RawSceneSwitch::On);
        // Человек включает и снова выключает тумблер — закреп остаётся сильнее на этот запуск, файл получает ЕГО выбор.
        applied(store.apply(SettingChange::DebugRawScene(RawSceneSwitch::On)));
        applied(store.apply(SettingChange::DebugRawScene(RawSceneSwitch::Off)));
        assert_eq!(
            store.launch_pins().raw_scene_over(RawSceneSwitch::Off),
            RawSceneSwitch::On
        );
    }
    assert_eq!(
        read_json(dir.path())["settings"]["debug"]["raw_scene"],
        json!("off"),
        "на диск ушёл выбор человека, закреп запуска не записан"
    );
    let unpinned = open(dir.path());
    let chosen = unpinned.store.snapshot().settings.debug.raw_scene;
    assert_eq!(unpinned.store.launch_pins().raw_scene_over(chosen), RawSceneSwitch::Off);
}

#[test]
fn the_pin_is_read_from_the_store_config_json_and_a_bad_value_names_the_field() {
    let dir = TempDir::new("raw-scene-pin-config");
    for (text, expected) in [("on", RawSceneSwitch::On), ("off", RawSceneSwitch::Off)] {
        let config: StoreConfig = serde_json::from_str(&format!(
            r#"{{"mode":"in_memory","launch_pins":{{"raw_scene":"{text}"}}}}"#
        ))
        .expect("конфиг читается");
        assert_eq!(config.mode, StoreMode::InMemory);
        assert_eq!(config.launch_pins.raw_scene, Some(expected));
        let opened =
            SettingsStore::open(dir.path(), &config, LegacyWhiteSource::UnavailableThisRun).expect("конфиг верен");
        assert_eq!(opened.store.launch_pins().raw_scene, Some(expected));
    }
    assert_eq!(
        fs::read_dir(dir.path()).expect("каталог").count(),
        0,
        "режим памяти файлов не создаёт"
    );
    let error = serde_json::from_str::<StoreConfig>(r#"{"launch_pins":{"raw_scene":"maybe"}}"#)
        .expect_err("неверное значение отвергается");
    let text = error.to_string();
    assert!(text.contains("launch_pins.raw_scene"), "ошибка называет поле: {text}");
    assert!(text.contains("maybe"), "и значение: {text}");
    assert!(
        serde_json::from_str::<StoreConfig>(r#"{"launch_pins":{"raw_scene":"on","unknown":1}}"#).is_err(),
        "неизвестные поля по-прежнему запрещены"
    );
    assert_eq!(
        serde_json::from_str::<StoreConfig>("{}")
            .expect("пустой конфиг")
            .launch_pins
            .raw_scene,
        None
    );
}
