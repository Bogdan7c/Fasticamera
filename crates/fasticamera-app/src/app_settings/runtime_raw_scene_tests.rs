//! Закреп запуска тумблера «RAW Scene» (`--raw-scene` приёмки, sim-04): все потребители читают ДЕЙСТВУЮЩЕЕ значение
//! (закреп поверх выбора), журнал сцены включается по нему даже при `flight_recorder off`, снимок и файл остаются
//! выбором человека.

use std::sync::Arc;

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig, StoreMode};
use camera_screen::{CameraActivityWish, DebugBadgeVisibility, ScreenAction};
use settings_contract::{FlightRecorderSwitch, RawSceneSwitch, SettingChange};

use super::runtime_video_tests::{AcceptingRender, RecordingEngine, SharedEngine, TempDirectory};
use super::startup::open_app_settings;
use super::{SettingsRuntime, SettingsWiring};
use crate::app_directory::AppDirectory;
use crate::flight_recorder::FlightRecorderLink;
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, start_recorder};
use crate::runtime_config::RuntimeConfig;
use crate::still_plan_settings::StillPlanSettingsSource;

/// Хранилище в памяти с закрепом сцены (`None` — запуск без `--raw-scene`).
fn store_pinned(pin: Option<RawSceneSwitch>) -> SettingsStore {
    let config = StoreConfig {
        mode: StoreMode::InMemory,
        launch_pins: LaunchPins {
            raw_scene: pin,
            ..LaunchPins::default()
        },
        ..StoreConfig::default()
    };
    SettingsStore::open(
        std::env::temp_dir().as_path(),
        &config,
        LegacyWhiteSource::UnavailableThisRun,
    )
    .expect("конфиг верен")
    .store
}

fn runtime_over(store: &SettingsStore, link: &FlightRecorderLink) -> SettingsRuntime {
    let wiring = SettingsWiring {
        store: store.clone(),
        still_plan: StillPlanSettingsSource::default(),
        flight_recorder: link.clone(),
        scene_stream: None,
    };
    wiring.runtime_for_screen(
        Box::new(SharedEngine(Arc::new(RecordingEngine::default()))),
        Arc::new(AcceptingRender),
    )
}

fn unavailable_link() -> FlightRecorderLink {
    FlightRecorderLink::unavailable("в тесте журнал не подключён")
}

#[test]
fn the_runtime_reports_the_pinned_switch_over_the_choice_and_keeps_the_snapshot_untouched() {
    let cases = [
        (None, RawSceneSwitch::Off, RawSceneSwitch::Off),
        (None, RawSceneSwitch::On, RawSceneSwitch::On),
        (Some(RawSceneSwitch::On), RawSceneSwitch::Off, RawSceneSwitch::On),
        (Some(RawSceneSwitch::Off), RawSceneSwitch::On, RawSceneSwitch::Off),
    ];
    for (pin, chosen, effective) in cases {
        let store = store_pinned(pin);
        if chosen.is_on() {
            store.apply(SettingChange::DebugRawScene(chosen));
        }
        let runtime = runtime_over(&store, &unavailable_link());
        assert_eq!(
            runtime.raw_scene_switch(),
            effective,
            "закреп {pin:?} / выбор {chosen:?}"
        );
        assert_eq!(
            store.snapshot().settings.debug.raw_scene,
            chosen,
            "снимок хранит выбор человека, закреп в него не попал"
        );
    }
}

#[test]
fn a_pinned_scene_turns_the_journal_on_even_with_the_launch_off_and_the_recorder_switch_off() {
    let journal_dir = TempDirectory::new("raw-scene-pin-journal-on");
    let store = store_pinned(Some(RawSceneSwitch::On));
    assert_eq!(
        store.snapshot().settings.debug.flight_recorder,
        FlightRecorderSwitch::Off,
        "выбор человека: журнал выключен"
    );
    let recorder = start_recorder(journal_dir.path(), Some("off"));
    let link = recorder.link().clone();

    runtime_over(&store, &link).drive(CameraActivityWish::Live);

    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(
        link.sink().is_base_active(),
        "закреп сцены включил журнал вопреки `flight_recorder off` (FR43)"
    );
}

#[test]
fn a_scene_chosen_by_the_human_but_pinned_off_does_not_turn_the_journal_on() {
    let journal_dir = TempDirectory::new("raw-scene-pin-journal-off");
    let store = store_pinned(Some(RawSceneSwitch::Off));
    store.apply(SettingChange::DebugRawScene(RawSceneSwitch::On));
    let recorder = start_recorder(journal_dir.path(), Some("off"));
    let link = recorder.link().clone();

    runtime_over(&store, &link).drive(CameraActivityWish::Live);

    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    assert!(
        !link.sink().is_base_active(),
        "закреп off прячет включённый тумблер сцены: журнал остался под `off`"
    );
}

fn app_directory(label: &str) -> (AppDirectory, TempDirectory) {
    let folder = TempDirectory::new(label);
    let directory = AppDirectory::new(folder.path().to_string_lossy().into_owned()).expect("папка годится");
    (directory, folder)
}

fn config_with_pins(launch_pins: &str) -> RuntimeConfig {
    RuntimeConfig::from_json(&format!(
        r#"{{"build_type":"debug","log_filter":"info","camera":{{"white_memory":{{"mode":"none"}}}},"app_config":{{"mode":"in_memory","launch_pins":{launch_pins}}}}}"#
    ))
    .expect("конфиг верен")
}

#[test]
fn the_startup_hands_over_the_effective_debug_group_with_the_pinned_switch() {
    let (directory, _folder) = app_directory("raw-scene-pin-startup");

    let pinned = open_app_settings(&directory, &config_with_pins(r#"{"raw_scene":"on"}"#)).expect("настройки открыты");
    assert_eq!(pinned.effective_raw_scene_switch(), RawSceneSwitch::On);
    assert_eq!(pinned.effective_debug().raw_scene, RawSceneSwitch::On);
    assert_eq!(
        pinned.snapshot.settings.debug.raw_scene,
        RawSceneSwitch::Off,
        "снимок на старте — выбор человека"
    );
    assert_eq!(
        pinned.effective_debug().flight_recorder,
        pinned.snapshot.settings.debug.flight_recorder,
        "остальные поля группы Debug не тронуты"
    );

    let unpinned = open_app_settings(&directory, &config_with_pins("{}")).expect("настройки открыты");
    assert_eq!(unpinned.effective_raw_scene_switch(), RawSceneSwitch::Off);
}

#[test]
fn a_wrong_pin_value_refuses_the_launch_and_names_the_field() {
    let error = RuntimeConfig::from_json(
        r#"{"build_type":"debug","log_filter":"info","app_config":{"launch_pins":{"raw_scene":"maybe"}}}"#,
    )
    .expect_err("неверный закреп отвергает запуск");
    let text = error.to_string();
    assert!(text.contains("raw_scene"), "{text}");
    assert!(text.contains("maybe"), "{text}");
}

#[test]
fn the_exact_json_shape_kotlin_sends_for_a_pinned_scene_run_is_accepted_and_carries_every_value() {
    // Ровно то, что собирает `NativeConfig.toJson` для `--raw-scene on` при `settings_memory none` и `flight_recorder off`.
    let config = RuntimeConfig::from_json(
        r#"{"build_type":"release","log_filter":"info",
            "app_config":{"mode":"in_memory","launch_pins":{"raw_scene":"on"}},
            "raw_scene":{"directory":"/storage/emulated/0/Android/data/dev.fasticamera/files/raw-scenes"},
            "flight_recorder":{"directory":"/journals","launch_override":"off"}}"#,
    )
    .expect("форма JSON от Kotlin принимается");

    assert_eq!(config.app_config().launch_pins.raw_scene, Some(RawSceneSwitch::On));
    assert_eq!(config.app_config().mode, StoreMode::InMemory);
    assert_eq!(
        config.raw_scene().directory.as_deref(),
        Some(std::path::Path::new(
            "/storage/emulated/0/Android/data/dev.fasticamera/files/raw-scenes"
        ))
    );
    assert_eq!(
        config.flight_recorder().launch_override(),
        Some(crate::flight_recorder::LaunchOverride::Off)
    );
}

/// Что значок «Debug» сообщён экрану в пачке действий кадра: `None` — действия про значок не было.
fn badge_fact_of(actions: &[ScreenAction]) -> Option<DebugBadgeVisibility> {
    actions.iter().find_map(|action| match action {
        ScreenAction::DebugBadgeFactChanged(visibility) => Some(*visibility),
        _ => None,
    })
}

#[test]
fn the_badge_fact_is_the_effective_value_pin_over_choice_for_every_combination() {
    let cases = [
        (None, RawSceneSwitch::Off, DebugBadgeVisibility::Hidden),
        (None, RawSceneSwitch::On, DebugBadgeVisibility::Shown),
        (
            Some(RawSceneSwitch::On),
            RawSceneSwitch::Off,
            DebugBadgeVisibility::Shown,
        ),
        // Закреп «выкл» скрывает значок и при выбранном человеком «вкл»: не «снимок ИЛИ закреп».
        (
            Some(RawSceneSwitch::Off),
            RawSceneSwitch::On,
            DebugBadgeVisibility::Hidden,
        ),
    ];
    for (pin, chosen, expected) in cases {
        let store = store_pinned(pin);
        if chosen.is_on() {
            store.apply(SettingChange::DebugRawScene(chosen));
        }
        let mut runtime = runtime_over(&store, &unavailable_link());

        let actions = runtime.drive(CameraActivityWish::Live);

        assert_eq!(
            badge_fact_of(&actions),
            Some(expected),
            "закреп {pin:?} / выбор {chosen:?}"
        );
    }
}

#[test]
fn the_badge_fact_is_sent_once_per_value_and_again_when_the_value_changes() {
    let store = store_pinned(None);
    let mut runtime = runtime_over(&store, &unavailable_link());

    let first = runtime.drive(CameraActivityWish::Live);
    let second = runtime.drive(CameraActivityWish::Live);
    store.apply(SettingChange::DebugRawScene(RawSceneSwitch::On));
    let after_switch = runtime.drive(CameraActivityWish::Live);

    assert_eq!(
        badge_fact_of(&first),
        Some(DebugBadgeVisibility::Hidden),
        "новый экран узнаёт значение сразу"
    );
    assert_eq!(badge_fact_of(&second), None, "значение то же — повтора нет");
    assert_eq!(badge_fact_of(&after_switch), Some(DebugBadgeVisibility::Shown));
}
