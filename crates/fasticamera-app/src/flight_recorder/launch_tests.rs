//! Секция `flight_recorder` конфига запуска: форма JSON, которую собирает Kotlin, и отказ с именем поля.

use settings_contract::FlightRecorderSwitch;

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
fn launch_override_beats_the_setting_in_both_directions_and_layers_follow_the_launch_config() {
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
        let desired = launch.desired_for(setting);
        assert_eq!(desired.enabled, expected, "{launch_override:?} / {setting:?}");
        assert!(desired.layers.is_empty(), "слоёв в продукте пока нет (FR17)");
    }
}
