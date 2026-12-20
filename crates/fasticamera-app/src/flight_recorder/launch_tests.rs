//! Секция `flight_recorder` конфига запуска: форма JSON, которую собирает Kotlin, и отказ с именем поля.

use settings_contract::{DebugSettings, FlightRecorderSwitch};

use super::*;

fn section(json: &str) -> FlightRecorderSection {
    serde_json::from_str(json).expect("JSON секции разобран")
}

#[test]
fn the_json_kotlin_builds_gives_the_directory_and_the_launch_override() {
    // Ровно та форма, которую строит `NativeConfig.toJson()` при `-e flight_recorder on`.
    let launch = section(r#"{"directory":"/storage/emulated/0/Android/data/dev.fasticamera/files/flight-recorder","launch_override":"on"}"#)
        .validate()
        .expect("секция верна");

    assert_eq!(
        launch.directory().map(|path| path.to_string_lossy().into_owned()),
        Some("/storage/emulated/0/Android/data/dev.fasticamera/files/flight-recorder".to_owned())
    );
    assert_eq!(launch.launch_override(), Some(LaunchOverride::On));
    assert_eq!(
        launch.journal_config(),
        &frame_journal::JournalConfig::default(),
        "умолчания службы"
    );
}

#[test]
fn a_missing_section_means_no_directory_and_no_override() {
    let launch = FlightRecorderSection::default()
        .validate()
        .expect("пустая секция верна");
    assert_eq!(launch.directory(), None);
    assert_eq!(launch.launch_override(), None);
}

#[test]
fn journal_settings_are_overridden_field_by_field_and_the_rest_keep_service_defaults() {
    let launch = section(r#"{"directory":"/d","queue_capacity":64,"prehistory_ms":500}"#)
        .validate()
        .expect("верна");
    let defaults = frame_journal::JournalConfig::default();
    assert_eq!(launch.journal_config().queue_capacity, 64);
    assert_eq!(launch.journal_config().prehistory_ms, 500);
    assert_eq!(launch.journal_config().flush_interval_ms, defaults.flush_interval_ms);
}

#[test]
fn every_rejected_value_names_its_field() {
    let cases = [
        (r#"{"launch_override":"maybe"}"#, "flight_recorder.launch_override"),
        (r#"{"directory":"  "}"#, "flight_recorder.directory"),
        (r#"{"layers":["no_such_layer"]}"#, "flight_recorder.layers"),
        (r#"{"layers":"everything"}"#, "flight_recorder.layers"),
        (r#"{"summary_grid_side":0}"#, "flight_recorder.summary_grid_side"),
        (r#"{"summary_grid_side":33}"#, "flight_recorder.summary_grid_side"),
        (
            r#"{"summary_grid_side":16,"summary_grid_max_side":8}"#,
            "flight_recorder.summary_grid_side",
        ),
        (r#"{"warp_grid":"everything"}"#, "flight_recorder.warp_grid"),
        (r#"{"warp_grid":"Full"}"#, "flight_recorder.warp_grid"),
        (r#"{"warp_grid":""}"#, "flight_recorder.warp_grid"),
        (r#"{"stabilization_queue_capacity":0}"#, "stabilization_queue_capacity"),
        (r#"{"processing_queue_capacity":0}"#, "processing_queue_capacity"),
        (r#"{"processing_queue_capacity":999999}"#, "processing_queue_capacity"),
        (r#"{"three_a_queue_capacity":0}"#, "three_a_queue_capacity"),
        (r#"{"three_a_queue_capacity":999999}"#, "three_a_queue_capacity"),
        (r#"{"summary_grid_max_side":33}"#, "summary_grid_max_side"),
        (r#"{"summary_grid_max_side":0}"#, "summary_grid_max_side"),
        (r#"{"summary_queue_capacity":0}"#, "summary_queue_capacity"),
        (r#"{"queue_capacity":0}"#, "queue_capacity"),
        (r#"{"flush_interval_ms":999999}"#, "flush_interval_ms"),
        (r#"{"command_timeout_ms":0}"#, "command_timeout_ms"),
    ];
    for (json, field) in cases {
        let error = section(json).validate().expect_err(json);
        assert!(
            error.to_string().contains(field),
            "{json}: «{error}» не называет {field}"
        );
    }
}

#[test]
fn an_unknown_field_in_the_section_is_an_error_not_a_silent_ignore() {
    let error = serde_json::from_str::<FlightRecorderSection>(r#"{"directry":"/d"}"#).expect_err("опечатка");
    assert!(error.to_string().contains("directry"), "{error}");
}

#[test]
fn launch_override_beats_the_setting_in_both_directions_and_layers_stay_with_the_settings() {
    let cases = [
        (None, FlightRecorderSwitch::Off, false),
        (None, FlightRecorderSwitch::On, true),
        (Some("on"), FlightRecorderSwitch::Off, true),
        (Some("off"), FlightRecorderSwitch::On, false),
    ];
    for (launch_override, setting, expected) in cases {
        let launch = FlightRecorderSection {
            launch_override: launch_override.map(str::to_owned),
            ..FlightRecorderSection::default()
        }
        .validate()
        .expect("верна");
        let desired = launch.desired_for(DebugSettings::default().with_recorder(setting));
        assert_eq!(desired.enabled, expected, "{launch_override:?} / {setting:?}");
        assert!(desired.layers.is_empty(), "слои по умолчанию выключены (FR23)");
    }
}

#[test]
fn the_raw_scene_switch_turns_the_journal_on_by_itself_and_beats_a_launch_off() {
    // Сцена без журнала не сверяется с кадрами (FR43, FR70): включённый тумблер «RAW Scene» включает журнал сам и
    // сильнее закрепа запуска `off`. Тумблер выключен — решают прежние правила (`off` выключает, `on` включает).
    let scene_on = DebugSettings {
        raw_scene: settings_contract::RawSceneSwitch::On,
        ..DebugSettings::default()
    };
    let cases = [
        (None, DebugSettings::default(), false),
        (None, scene_on, true),
        (Some("on"), DebugSettings::default(), true),
        (Some("on"), scene_on, true),
        (Some("off"), DebugSettings::default(), false),
        (Some("off"), scene_on, true),
        (
            Some("off"),
            DebugSettings::default().with_recorder(FlightRecorderSwitch::On),
            false,
        ),
    ];
    for (launch_override, settings, expected) in cases {
        let launch = FlightRecorderSection {
            launch_override: launch_override.map(str::to_owned),
            ..FlightRecorderSection::default()
        }
        .validate()
        .expect("верна");
        assert_eq!(
            launch.desired_for(settings).enabled,
            expected,
            "{launch_override:?} / сцена {:?} / журнал {:?}",
            settings.raw_scene,
            settings.flight_recorder
        );
    }
}

#[test]
fn the_error_for_a_wrong_shape_of_layers_names_the_field() {
    // Число вместо слова или списка: форма не подходит, ошибку даёт разбор JSON, и в ней имя поля.
    let error = serde_json::from_str::<FlightRecorderSection>(r#"{"layers":5}"#).expect_err("число вместо списка");
    assert!(error.to_string().contains("flight_recorder.layers"), "{error}");
}

#[test]
fn the_new_journal_limits_are_overridden_like_the_other_journal_fields() {
    let launch = section(r#"{"directory":"/d","summary_grid_max_side":8,"summary_queue_capacity":16}"#)
        .validate()
        .expect("верна");
    assert_eq!(launch.journal_config().summary_grid_max_side, 8);
    assert_eq!(launch.journal_config().summary_queue_capacity, 16);
    let defaults = frame_journal::JournalConfig::default();
    assert_eq!(launch.journal_config().queue_capacity, defaults.queue_capacity);
}

#[test]
fn the_stabilization_lane_capacity_is_overridden_like_the_other_journal_fields() {
    let launch = section(r#"{"directory":"/d","stabilization_queue_capacity":32}"#)
        .validate()
        .expect("верна");
    assert_eq!(launch.journal_config().stabilization_queue_capacity, 32);
    let defaults = frame_journal::JournalConfig::default();
    assert_eq!(
        launch.journal_config().summary_queue_capacity,
        defaults.summary_queue_capacity,
        "остальные поля — умолчания службы"
    );
    assert_eq!(
        section(r#"{"directory":"/d"}"#)
            .validate()
            .expect("верна")
            .journal_config()
            .stabilization_queue_capacity,
        defaults.stabilization_queue_capacity
    );
}

#[test]
fn the_processing_lane_capacity_is_overridden_like_the_other_journal_fields() {
    let defaults = frame_journal::JournalConfig::default();
    assert_eq!(defaults.processing_queue_capacity, 256);
    let launch = section(r#"{"directory":"/d","processing_queue_capacity":32}"#)
        .validate()
        .expect("верна");
    assert_eq!(launch.journal_config().processing_queue_capacity, 32);
    assert_eq!(
        launch.journal_config().stabilization_queue_capacity,
        defaults.stabilization_queue_capacity,
        "соседняя полоса осталась умолчанием"
    );
    assert_eq!(
        section(r#"{"directory":"/d"}"#)
            .validate()
            .expect("верна")
            .journal_config()
            .processing_queue_capacity,
        defaults.processing_queue_capacity
    );
}

#[test]
fn the_three_a_lane_capacity_is_overridden_without_touching_the_neighbour_lanes() {
    let defaults = frame_journal::JournalConfig::default();
    assert_eq!(
        defaults.three_a_queue_capacity,
        frame_journal::DEFAULT_THREE_A_QUEUE_CAPACITY
    );
    let launch = section(r#"{"directory":"/d","three_a_queue_capacity":64}"#)
        .validate()
        .expect("верна");
    assert_eq!(launch.journal_config().three_a_queue_capacity, 64);
    assert_eq!(
        launch.journal_config().processing_queue_capacity,
        defaults.processing_queue_capacity,
        "соседняя полоса осталась умолчанием"
    );
    assert_eq!(
        section(r#"{"directory":"/d"}"#)
            .validate()
            .expect("верна")
            .journal_config()
            .three_a_queue_capacity,
        defaults.three_a_queue_capacity
    );
}

#[test]
fn the_launch_layers_know_the_three_a_layers_by_name() {
    let launch = section(r#"{"directory":"/d","layers":["exposure","white","focus"]}"#)
        .validate()
        .expect("слои `exposure`, `white`, `focus` допустимы");
    let desired = launch.desired_for(DebugSettings::default().with_recorder(FlightRecorderSwitch::On));
    assert_eq!(
        desired.layers,
        frame_journal::LayerSet::empty()
            .with(frame_journal::JournalLayer::Exposure)
            .with(frame_journal::JournalLayer::White)
            .with(frame_journal::JournalLayer::Focus)
    );
}

#[test]
fn the_launch_summary_grid_accepts_32_by_default_limits_and_the_denoise_layer_by_name() {
    let launch = section(r#"{"directory":"/d","layers":["denoise"],"summary_grid_side":32}"#)
        .validate()
        .expect("32 и слой `denoise` допустимы");
    let desired = launch.desired_for(DebugSettings::default().with_recorder(FlightRecorderSwitch::On));
    assert_eq!(
        (desired.summary_grid.columns().get(), desired.summary_grid.rows().get()),
        (32, 32)
    );
    assert_eq!(
        desired.layers,
        frame_journal::LayerSet::empty().with(frame_journal::JournalLayer::Denoise)
    );
}

#[test]
fn the_launch_warp_grid_is_parsed_from_both_words() {
    for (word, expected) in [
        ("full", frame_journal::WarpGridDetail::Full),
        ("summary_only", frame_journal::WarpGridDetail::SummaryOnly),
    ] {
        let launch = section(&format!(r#"{{"warp_grid":"{word}"}}"#))
            .validate()
            .expect("верна");
        let desired = launch.desired_for(DebugSettings::default().with_recorder(FlightRecorderSwitch::On));
        assert_eq!(desired.warp_grid, expected, "{word}");
    }
}

#[test]
fn the_battery_current_period_defaults_to_one_second_and_comes_from_the_section() {
    let default = section(r#"{"directory":"/d"}"#).validate().expect("секция верна");
    assert_eq!(default.battery_current().period(), std::time::Duration::from_secs(1));

    let configured = section(r#"{"directory":"/d","battery_current":{"period_ms":500}}"#)
        .validate()
        .expect("секция верна");
    assert_eq!(
        configured.battery_current().period(),
        std::time::Duration::from_millis(500)
    );
}

#[test]
fn a_bad_battery_current_period_rejects_the_launch_with_the_field_name() {
    let error = section(r#"{"directory":"/d","battery_current":{"period_ms":5}}"#)
        .validate()
        .expect_err("5 мс — вне границ");
    assert!(
        error.to_string().contains("flight_recorder.battery_current.period_ms"),
        "ошибка называет поле: {error}"
    );
}
