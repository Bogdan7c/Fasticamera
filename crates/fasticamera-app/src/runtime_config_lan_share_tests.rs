//! Секция `lan_share` конфига запуска: Kotlin присылает `start` и `package`, остальное — переопределения пределов.

use super::*;
use crate::lan_sharing::SharingStartPin;

fn config(lan_share: &str) -> Result<RuntimeConfig, ConfigError> {
    RuntimeConfig::from_json(&format!(
        r#"{{"build_type":"debug","log_filter":"info","lan_share":{lan_share}}}"#
    ))
}

#[test]
fn without_the_section_sharing_has_no_pin_and_server_defaults() {
    let parsed = RuntimeConfig::from_json(r#"{"build_type":"release","log_filter":"info"}"#).expect("конфиг");

    assert_eq!(
        parsed.lan_share().start,
        None,
        "закрепа нет: раздача выключена до касания"
    );
    assert_eq!(
        parsed.lan_share().settings().expect("умолчания годны").server.port,
        lan_share::DEFAULT_PORT
    );
}

#[test]
fn the_launch_pin_and_the_package_from_kotlin_reach_the_section() {
    let parsed = config(r#"{"start":"on","package":"dev.fasticamera.debug"}"#).expect("конфиг");

    assert_eq!(parsed.lan_share().start, Some(SharingStartPin::On));
    assert_eq!(parsed.lan_share().package.as_deref(), Some("dev.fasticamera.debug"));
}

#[test]
fn a_bad_pin_an_unknown_key_and_a_zero_limit_refuse_the_launch_naming_the_culprit() {
    for (section, expected_part) in [
        (r#"{"start":"yes"}"#, "unknown variant `yes`"),
        (r#"{"sart":"on"}"#, "unknown field `sart`"),
        (r#"{"max_connections":0}"#, "max_connections"),
        (r#"{"network_check_ms":0}"#, "network_check_ms"),
    ] {
        let message = config(section).expect_err("конфиг отвергнут").to_string();
        assert!(message.contains(expected_part), "{section}: {message}");
    }
}

#[test]
fn the_sharing_section_never_touches_the_settings_store_config() {
    let with = config(r#"{"start":"on"}"#).expect("конфиг");
    let without = RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"info"}"#).expect("конфиг");

    assert_eq!(
        with.app_config(),
        without.app_config(),
        "закреп раздачи не меняет ни режим хранилища, ни закрепы настроек: в settings.json он не попадает"
    );
}
