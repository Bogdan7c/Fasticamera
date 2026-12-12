//! Секция `flight_recorder` конфига нативной части: JSON в форме, которую собирает Kotlin (`NativeConfig.toJson`),
//! разбирается; неверные значения отвергают запуск с именем поля.

use super::{ConfigError, RuntimeConfig};
use crate::flight_recorder::LaunchOverride;

fn with_section(section: &str) -> String {
    format!(r#"{{"build_type":"release","log_filter":"info","flight_recorder":{section}}}"#)
}

#[test]
fn a_config_without_the_section_has_no_directory_so_the_journal_is_unavailable() {
    let config = RuntimeConfig::from_json(r#"{"build_type":"release","log_filter":"info"}"#).expect("конфиг");
    assert_eq!(config.flight_recorder().directory(), None);
    assert_eq!(config.flight_recorder().launch_override(), None);
}

#[test]
fn the_json_kotlin_builds_for_every_build_gives_the_directory() {
    let config = RuntimeConfig::from_json(&with_section(
        r#"{"directory":"/storage/emulated/0/Android/data/dev.fasticamera/files/flight-recorder"}"#,
    ))
    .expect("конфиг");
    assert_eq!(
        config
            .flight_recorder()
            .directory()
            .map(|path| path.to_string_lossy().into_owned()),
        Some("/storage/emulated/0/Android/data/dev.fasticamera/files/flight-recorder".to_owned())
    );
    assert_eq!(
        config.flight_recorder().launch_override(),
        None,
        "без параметра запуска решает настройка"
    );
}

#[test]
fn the_launch_extra_turns_into_the_override_for_this_launch() {
    for (extra, expected) in [("on", LaunchOverride::On), ("off", LaunchOverride::Off)] {
        let config = RuntimeConfig::from_json(&with_section(&format!(
            r#"{{"directory":"/d","launch_override":"{extra}"}}"#
        )))
        .expect("конфиг");
        assert_eq!(config.flight_recorder().launch_override(), Some(expected));
    }
}

#[test]
fn a_bad_value_rejects_the_whole_config_and_names_the_field() {
    let error = RuntimeConfig::from_json(&with_section(r#"{"launch_override":"maybe"}"#)).expect_err("override");
    assert!(matches!(error, ConfigError::FlightRecorder(_)), "{error}");
    assert!(error.to_string().contains("flight_recorder.launch_override"), "{error}");

    let error =
        RuntimeConfig::from_json(&with_section(r#"{"directory":"/d","queue_capacity":0}"#)).expect_err("очередь");
    assert!(matches!(error, ConfigError::FlightRecorder(_)), "{error}");
    assert!(error.to_string().contains("queue_capacity"), "{error}");

    let error = RuntimeConfig::from_json(&with_section(r#"{"directry":"/d"}"#)).expect_err("опечатка");
    assert!(matches!(error, ConfigError::Malformed(_)), "{error}");
    assert!(error.to_string().contains("directry"), "{error}");
}
