//! Секция `flight_recorder.battery_current`: умолчание — раз в секунду, границы, неизвестное поле, имя поля в ошибке.

use std::time::Duration;

use super::{BatteryCurrentConfigError, BatteryCurrentSection};

fn parse(json: &str) -> Result<BatteryCurrentSection, serde_json::Error> {
    serde_json::from_str(json)
}

#[test]
fn the_default_period_is_one_second() {
    let config = BatteryCurrentSection::default().validate().expect("умолчание верно");
    assert_eq!(config.period(), Duration::from_secs(1));
}

#[test]
fn a_configured_period_replaces_the_default() {
    let config = parse(r#"{"period_ms": 250}"#)
        .expect("секция")
        .validate()
        .expect("верна");
    assert_eq!(config.period(), Duration::from_millis(250));
}

#[test]
fn a_period_outside_the_limits_is_rejected_with_the_field_name() {
    for value in [0, 99, 60_001] {
        let error = parse(&format!(r#"{{"period_ms": {value}}}"#))
            .expect("секция")
            .validate()
            .expect_err("вне границ");
        assert_eq!(
            error,
            BatteryCurrentConfigError::OutOfRange {
                field: "period_ms",
                value,
                min: 100,
                max: 60_000
            }
        );
        assert!(error.to_string().contains("flight_recorder.battery_current.period_ms"));
    }
    assert!(parse(r#"{"period_ms": 100}"#).expect("секция").validate().is_ok());
    assert!(parse(r#"{"period_ms": 60000}"#).expect("секция").validate().is_ok());
}

#[test]
fn an_unknown_field_is_a_loud_error_not_a_silent_default() {
    assert!(parse(r#"{"period": 1000}"#).is_err());
}
