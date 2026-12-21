//! Точные строки записи `battery_current`: знак и единицы на проводе, «нет значения» — нет поля (не `null`, не ноль).

use super::tests::assert_line;
use super::*;

#[test]
fn battery_current_full_line_keeps_vendor_sign_microamps_and_declared_convention() {
    assert_line(
        BaseRecord::BatteryCurrent(BatteryCurrentRecord {
            current_ua: Some(-482_000),
            discharge_sign: Some(CurrentSignConvention::NegativeWhenDischarging),
            voltage_mv: Some(4_011),
            battery_temp_dc: Some(312),
            charging: ChargingState::Discharging,
            power_source: PowerSource::Unplugged,
        }),
        r#"{"t":42,"n":7,"k":"battery_current","current_ua":-482000,"discharge_sign":"negative_when_discharging","voltage_mv":4011,"battery_temp_dc":312,"charging":"discharging","power_source":"unplugged"}"#,
    );
    assert_line(
        BaseRecord::BatteryCurrent(BatteryCurrentRecord {
            current_ua: Some(733_000),
            discharge_sign: Some(CurrentSignConvention::PositiveWhenDischarging),
            voltage_mv: Some(3_950),
            battery_temp_dc: Some(-15),
            charging: ChargingState::NotCharging,
            power_source: PowerSource::Unknown,
        }),
        r#"{"t":42,"n":7,"k":"battery_current","current_ua":733000,"discharge_sign":"positive_when_discharging","voltage_mv":3950,"battery_temp_dc":-15,"charging":"not_charging","power_source":"unknown"}"#,
    );
}

#[test]
fn battery_current_without_values_writes_no_fields_and_a_zero_current_is_a_real_value() {
    assert_line(
        BaseRecord::BatteryCurrent(BatteryCurrentRecord {
            current_ua: None,
            discharge_sign: None,
            voltage_mv: None,
            battery_temp_dc: None,
            charging: ChargingState::Unknown,
            power_source: PowerSource::Unknown,
        }),
        r#"{"t":42,"n":7,"k":"battery_current","charging":"unknown","power_source":"unknown"}"#,
    );
    assert_line(
        BaseRecord::BatteryCurrent(BatteryCurrentRecord {
            current_ua: Some(0),
            discharge_sign: None,
            voltage_mv: Some(0),
            battery_temp_dc: Some(0),
            charging: ChargingState::Full,
            power_source: PowerSource::Ac,
        }),
        r#"{"t":42,"n":7,"k":"battery_current","current_ua":0,"voltage_mv":0,"battery_temp_dc":0,"charging":"full","power_source":"ac"}"#,
    );
}
