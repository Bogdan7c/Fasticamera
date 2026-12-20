//! Секция `lan_share` конфига запуска: умолчания сервера, переопределения, закреп и отказы с именем поля.

use std::time::Duration;

use super::*;

fn parse(json: &str) -> LanShareSection {
    serde_json::from_str(json).expect("секция разбирается")
}

#[test]
fn an_empty_section_gives_the_server_defaults_and_no_pin() {
    let section = parse("{}");
    let settings = section.settings().expect("умолчания годны");
    let defaults = lan_share::LanShareConfig::default();

    assert_eq!(section.start, None, "закрепа нет: раздача выключена до касания");
    assert_eq!(settings.server.port, defaults.port);
    assert_eq!(settings.server.max_connections, defaults.max_connections);
    assert_eq!(settings.server.send_step_bytes, defaults.send_step_bytes);
    assert_eq!(settings.server.stop_deadline, defaults.stop_deadline);
    assert_eq!(settings.network_check, Duration::from_millis(DEFAULT_NETWORK_CHECK_MS));
    assert_eq!(
        settings.pause_close_wait,
        Duration::from_millis(DEFAULT_PAUSE_CLOSE_WAIT_MS)
    );
}

#[test]
fn every_field_overrides_exactly_its_own_number() {
    let section = parse(
        r#"{"start":"on","package":"dev.fasticamera.debug","port":48000,"max_connections":3,"max_request_bytes":4096,
        "send_step_bytes":65536,"idle_timeout_ms":1000,"request_head_timeout_ms":2000,"send_stall_timeout_ms":3000,
        "gate_poll_ms":40,"stop_deadline_ms":1500,"close_linger_ms":70,"network_check_ms":500,"pause_close_wait_ms":900}"#,
    );
    let settings = section.settings().expect("числа годны");

    assert_eq!(section.start, Some(SharingStartPin::On));
    assert_eq!(section.package.as_deref(), Some("dev.fasticamera.debug"));
    assert_eq!(settings.server.port, 48000);
    assert_eq!(settings.server.max_connections, 3);
    assert_eq!(settings.server.max_request_bytes, 4096);
    assert_eq!(settings.server.send_step_bytes, 65536);
    assert_eq!(settings.server.idle_timeout, Duration::from_millis(1000));
    assert_eq!(settings.server.request_head_timeout, Duration::from_millis(2000));
    assert_eq!(settings.server.send_stall_timeout, Duration::from_millis(3000));
    assert_eq!(settings.server.gate_poll, Duration::from_millis(40));
    assert_eq!(settings.server.stop_deadline, Duration::from_millis(1500));
    assert_eq!(settings.server.close_linger, Duration::from_millis(70));
    assert_eq!(settings.network_check, Duration::from_millis(500));
    assert_eq!(settings.pause_close_wait, Duration::from_millis(900));
}

#[test]
fn the_start_pin_accepts_only_on_and_off() {
    assert_eq!(parse(r#"{"start":"off"}"#).start, Some(SharingStartPin::Off));
    for bad in [
        r#"{"start":"maybe"}"#,
        r#"{"start":"ON"}"#,
        r#"{"start":true}"#,
        r#"{"start":""}"#,
    ] {
        assert!(
            serde_json::from_str::<LanShareSection>(bad).is_err(),
            "{bad} отвергнуто"
        );
    }
}

#[test]
fn unknown_keys_and_zero_numbers_are_refused_with_the_field_name() {
    assert!(
        serde_json::from_str::<LanShareSection>(r#"{"prot":1}"#).is_err(),
        "опечатка не молчит"
    );

    for (json, field) in [
        (r#"{"max_connections":0}"#, "max_connections"),
        (r#"{"gate_poll_ms":0}"#, "gate_poll"),
        (r#"{"stop_deadline_ms":0}"#, "stop_deadline"),
    ] {
        let message = parse(json).validate().expect_err("ноль отвергнут").to_string();
        assert!(message.contains(field), "{message} называет {field}");
    }
    for (json, field) in [
        (r#"{"network_check_ms":0}"#, "network_check_ms"),
        (r#"{"pause_close_wait_ms":0}"#, "pause_close_wait_ms"),
    ] {
        let message = parse(json).validate().expect_err("ноль отвергнут").to_string();
        assert!(message.contains(field), "{message} называет {field}");
    }
    assert!(matches!(
        parse(r#"{"package":"  "}"#).validate(),
        Err(LanShareSectionError::BlankPackage)
    ));
}
