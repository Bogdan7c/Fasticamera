//! Тумблер «Pause Preview» (FR106) в хранилище: умолчание, запись и чтение, файл без поля, закреп запуска (сильнее
//! выбора человека, в файл и снимок не попадает), разбор закрепа из конфига с именем поля в ошибке.

use serde_json::json;
use settings_contract::{
    DebugSettings, FlightRecorderSwitch, PAUSE_PREVIEW_DEFAULT, PausePreviewSwitch, SettingChange,
};
use std::fs;

use super::{FILE_NAME, applied, fast_config, open, read_json};
use crate::test_support::TempDir;
use crate::{LaunchPins, LegacyWhiteChoices, LegacyWhiteSource, SettingsStore, StoreConfig};

fn pins_of(pause_preview: Option<PausePreviewSwitch>) -> LaunchPins {
    LaunchPins {
        pause_preview,
        ..LaunchPins::default()
    }
}

#[test]
fn the_switch_starts_at_the_default_is_persisted_and_seen_after_reopen() {
    let dir = TempDir::new("pause-preview-switch");
    {
        let opened = open(dir.path());
        assert_eq!(
            opened.store.snapshot().settings.debug.pause_preview,
            PAUSE_PREVIEW_DEFAULT,
            "первый запуск: умолчание"
        );
        let after = applied(
            opened
                .store
                .apply(SettingChange::DebugPausePreview(PausePreviewSwitch::Off)),
        );
        assert_eq!(after.settings.debug.pause_preview, PausePreviewSwitch::Off);
        assert_eq!(
            after.settings.debug.raw_scene,
            DebugSettings::default().raw_scene,
            "чужие тумблеры группы не тронуты"
        );
    } // закрытие дописывает последнее
    assert_eq!(
        read_json(dir.path())["settings"]["debug"]["pause_preview"],
        json!("off")
    );
    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.debug.pause_preview,
        PausePreviewSwitch::Off,
        "выбор пережил перезапуск"
    );
}

#[test]
fn a_file_without_the_field_reads_with_the_default_and_keeps_the_rest_of_the_group() {
    let dir = TempDir::new("pause-preview-old-file");
    {
        let opened = open(dir.path());
        applied(
            opened
                .store
                .apply(SettingChange::FlightRecorder(FlightRecorderSwitch::On)),
        );
    }
    // Файл от сборки до этой сессии: в группе нет поля `pause_preview`.
    let mut file = read_json(dir.path());
    file["settings"]["debug"]
        .as_object_mut()
        .expect("группа debug есть")
        .remove("pause_preview")
        .expect("поле записано");
    fs::write(dir.path().join(FILE_NAME), serde_json::to_vec(&file).expect("json")).expect("запись файла");

    let reopened = open(dir.path());

    let debug = reopened.store.snapshot().settings.debug;
    assert_eq!(debug.pause_preview, PAUSE_PREVIEW_DEFAULT, "нет поля — умолчание");
    assert_eq!(debug.flight_recorder, FlightRecorderSwitch::On, "остальное прочитано");
}

#[test]
fn a_pin_beats_the_chosen_switch_in_both_directions_and_debug_over_replaces_only_that_field() {
    for chosen in [PausePreviewSwitch::Off, PausePreviewSwitch::On] {
        assert_eq!(
            pins_of(None).pause_preview_over(chosen),
            chosen,
            "без закрепа решает настройка"
        );
        for pinned in [PausePreviewSwitch::Off, PausePreviewSwitch::On] {
            assert_eq!(
                pins_of(Some(pinned)).pause_preview_over(chosen),
                pinned,
                "закреп {pinned:?} сильнее выбора {chosen:?}"
            );
        }
    }
    let chosen = DebugSettings {
        flight_recorder: FlightRecorderSwitch::On,
        pause_preview: PausePreviewSwitch::On,
        ..DebugSettings::default()
    };
    let pinned_off = pins_of(Some(PausePreviewSwitch::Off)).debug_over(chosen);
    assert_eq!(pinned_off.pause_preview, PausePreviewSwitch::Off);
    assert_eq!(
        DebugSettings {
            pause_preview: PausePreviewSwitch::On,
            ..pinned_off
        },
        chosen,
        "журнал, слои, сетки и сцена остались выбором человека"
    );
}

#[test]
fn the_pin_never_reaches_the_snapshot_or_the_file() {
    let dir = TempDir::new("pause-preview-pin");
    let pinned = StoreConfig {
        launch_pins: pins_of(Some(PausePreviewSwitch::Off)),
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
        let chosen = store.snapshot().settings.debug.pause_preview;
        assert_eq!(chosen, PAUSE_PREVIEW_DEFAULT, "снимок хранит выбор человека");
        assert_eq!(store.launch_pins().pause_preview_over(chosen), PausePreviewSwitch::Off);
        // Человек выключает и снова включает тумблер — закреп остаётся сильнее на этот запуск, а файл получает ЕГО выбор.
        applied(store.apply(SettingChange::DebugPausePreview(PausePreviewSwitch::Off)));
        applied(store.apply(SettingChange::DebugPausePreview(PausePreviewSwitch::On)));
        assert_eq!(
            store.launch_pins().pause_preview_over(PausePreviewSwitch::On),
            PausePreviewSwitch::Off
        );
    }
    assert_eq!(read_json(dir.path())["settings"]["debug"]["pause_preview"], json!("on"));
    let unpinned = open(dir.path());
    let chosen = unpinned.store.snapshot().settings.debug.pause_preview;
    assert_eq!(
        unpinned.store.launch_pins().pause_preview_over(chosen),
        PausePreviewSwitch::On
    );
}

#[test]
fn the_pin_is_read_from_the_store_config_json_and_a_bad_value_names_the_field() {
    for (text, expected) in [("on", PausePreviewSwitch::On), ("off", PausePreviewSwitch::Off)] {
        let config: StoreConfig = serde_json::from_str(&format!(r#"{{"launch_pins":{{"pause_preview":"{text}"}}}}"#))
            .expect("конфиг читается");
        assert_eq!(config.launch_pins.pause_preview, Some(expected));
    }
    let error = serde_json::from_str::<StoreConfig>(r#"{"launch_pins":{"pause_preview":"maybe"}}"#)
        .expect_err("неверное значение отвергается");
    let text = error.to_string();
    assert!(
        text.contains("launch_pins.pause_preview"),
        "ошибка называет поле: {text}"
    );
    assert!(text.contains("maybe"), "и значение: {text}");
    assert_eq!(
        serde_json::from_str::<StoreConfig>("{}")
            .expect("пустой конфиг")
            .launch_pins
            .pause_preview,
        None,
        "нет закрепа — решает настройка"
    );
}
