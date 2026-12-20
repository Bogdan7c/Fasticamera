//! Показание батареи → запись `battery_current`: числа, единицы, знак и «нет значения».

use frame_journal::record::{BatteryCurrentRecord, ChargingState, CurrentSignConvention, PowerSource};
use shell_contract::clock::MonotonicNanos;
use shell_contract::power::{
    BatteryCurrent, BatterySample, ChargingState as ShellCharging, DeciCelsius, DischargeSign, MicroAmpHours,
    MilliVolts, PowerPlug,
};

use super::battery_current_of;

fn on_battery(raw_current_microamps: Option<i64>) -> BatterySample {
    BatterySample {
        at: MonotonicNanos::from_nanos(5),
        current: raw_current_microamps.map(BatteryCurrent::from_raw_microamps),
        charge_counter: Some(MicroAmpHours::from_microamp_hours(3_000_000)),
        charging: ShellCharging::Discharging,
        plug: PowerPlug::Unplugged,
        temperature: Some(DeciCelsius::from_deci_celsius(312)),
        level_percent: Some(64),
        voltage: Some(MilliVolts::from_millivolts(4_011)),
    }
}

#[test]
fn the_record_carries_the_vendor_current_voltage_temperature_and_power_state() {
    let record = battery_current_of(
        &on_battery(Some(-482_000)),
        Some(DischargeSign::NegativeWhenDischarging),
    );
    assert_eq!(
        record,
        BatteryCurrentRecord {
            current_ua: Some(-482_000),
            discharge_sign: Some(CurrentSignConvention::NegativeWhenDischarging),
            voltage_mv: Some(4_011),
            battery_temp_dc: Some(312),
            charging: ChargingState::Discharging,
            power_source: PowerSource::Unplugged,
        }
    );
}

#[test]
fn the_sign_is_never_flipped_by_the_application_only_declared() {
    let positive_is_discharge =
        battery_current_of(&on_battery(Some(482_000)), Some(DischargeSign::PositiveWhenDischarging));
    assert_eq!(positive_is_discharge.current_ua, Some(482_000), "знак вендора остался");
    assert_eq!(
        positive_is_discharge.discharge_sign,
        Some(CurrentSignConvention::PositiveWhenDischarging)
    );
    let undeclared = battery_current_of(&on_battery(Some(482_000)), None);
    assert_eq!(undeclared.current_ua, Some(482_000));
    assert_eq!(
        undeclared.discharge_sign, None,
        "знак не объявлен — поля нет, угадывать запись не берётся"
    );
}

#[test]
fn an_unknown_current_is_no_value_and_a_zero_current_is_zero() {
    let unknown = battery_current_of(&on_battery(None), Some(DischargeSign::NegativeWhenDischarging));
    assert_eq!(unknown.current_ua, None, "платформа ток не дала — это не 0 мкА");
    assert_eq!(unknown.discharge_sign, None, "соглашение пишется только вместе с током");
    assert_eq!(unknown.voltage_mv, Some(4_011), "остальные поля при этом на месте");

    let zero = battery_current_of(&on_battery(Some(0)), Some(DischargeSign::NegativeWhenDischarging));
    assert_eq!(zero.current_ua, Some(0));
}

#[test]
fn missing_voltage_and_temperature_and_a_garbage_temperature_leave_no_fields() {
    let mut sample = on_battery(Some(-1));
    sample.voltage = None;
    sample.temperature = None;
    let record = battery_current_of(&sample, None);
    assert_eq!((record.voltage_mv, record.battery_temp_dc), (None, None));

    sample.temperature = Some(DeciCelsius::from_deci_celsius(1_000_000));
    assert_eq!(
        battery_current_of(&sample, None).battery_temp_dc,
        None,
        "мусор платформы не обрезается до i16"
    );
}

#[test]
fn external_power_is_visible_in_the_record() {
    let mut sample = on_battery(Some(300_000));
    sample.charging = ShellCharging::Charging;
    sample.plug = PowerPlug::Usb;
    let record = battery_current_of(&sample, None);
    assert_eq!(record.charging, ChargingState::Charging);
    assert_eq!(record.power_source, PowerSource::Usb);
}
