//! Разбор лёгкого чтения состояния батареи: коды Android → нейтральные значения, «нет значения» → `None`.

use shell_contract::power::{ChargingState, DeciCelsius, PowerPlug};

use super::{BATTERY_STATE_LAYOUT_VERSION, BatteryStateWireError, decode_battery_state, slot};

const ABSENT_EXTRA: i64 = i32::MIN as i64;

/// Ответ Kotlin: `status`, `plugged`, температура (дес. °C), `level`, `scale`.
fn answer(status: i64, plugged: i64, temperature: i64, level: i64, scale: i64) -> [i64; slot::COUNT] {
    let mut slots = [0; slot::COUNT];
    slots[slot::LAYOUT_VERSION] = BATTERY_STATE_LAYOUT_VERSION;
    slots[slot::STATUS] = status;
    slots[slot::PLUGGED] = plugged;
    slots[slot::TEMPERATURE_DECI_CELSIUS] = temperature;
    slots[slot::LEVEL] = level;
    slots[slot::SCALE] = scale;
    slots
}

#[test]
fn a_phone_on_the_battery_decodes_into_every_field() {
    // BATTERY_STATUS_DISCHARGING = 3, питания нет, 31,2 °C, 64 из 100.
    let state = decode_battery_state(&answer(3, 0, 312, 64, 100)).expect("разбор");
    assert_eq!(state.charging, ChargingState::Discharging);
    assert_eq!(state.plug, PowerPlug::Unplugged);
    assert_eq!(state.temperature, Some(DeciCelsius::from_deci_celsius(312)));
    assert_eq!(state.level_percent, Some(64));
}

#[test]
fn every_external_power_code_keeps_its_source_and_a_charging_status() {
    // BATTERY_STATUS_CHARGING = 2; plugged: 1 — AC, 2 — USB, 4 — беспроводная, 8 — док.
    let sources = [
        (1, PowerPlug::Ac),
        (2, PowerPlug::Usb),
        (4, PowerPlug::Wireless),
        (8, PowerPlug::Dock),
    ];
    for (code, expected) in sources {
        let state = decode_battery_state(&answer(2, code, 301, 50, 100)).expect("разбор");
        assert_eq!(state.plug, expected, "код питания {code}");
        assert_eq!(state.charging, ChargingState::Charging);
    }
}

#[test]
fn missing_extras_become_none_and_unknown_not_zero() {
    let state = decode_battery_state(&answer(
        ABSENT_EXTRA,
        ABSENT_EXTRA,
        ABSENT_EXTRA,
        ABSENT_EXTRA,
        ABSENT_EXTRA,
    ))
    .expect("разбор");
    assert_eq!(state.charging, ChargingState::Unknown);
    assert_eq!(state.plug, PowerPlug::Unknown, "питание неизвестно, а не «на батарее»");
    assert_eq!(state.temperature, None, "нет температуры — не 0,0 °C");
    assert_eq!(state.level_percent, None, "нет уровня — не 0 %");
}

#[test]
fn level_is_scaled_to_percent_and_a_negative_temperature_survives() {
    let state = decode_battery_state(&answer(5, 0, -35, 150, 200)).expect("разбор");
    assert_eq!(state.level_percent, Some(75), "150 из 200");
    assert_eq!(state.temperature, Some(DeciCelsius::from_deci_celsius(-35)));
    assert_eq!(state.charging, ChargingState::Full);
}

#[test]
fn a_foreign_layout_is_an_error_not_a_guess() {
    let mut wrong_version = answer(3, 0, 300, 50, 100);
    wrong_version[slot::LAYOUT_VERSION] = BATTERY_STATE_LAYOUT_VERSION + 1;
    assert_eq!(
        decode_battery_state(&wrong_version),
        Err(BatteryStateWireError::UnsupportedLayoutVersion {
            expected: BATTERY_STATE_LAYOUT_VERSION,
            actual: BATTERY_STATE_LAYOUT_VERSION + 1
        })
    );
    assert_eq!(
        decode_battery_state(&[BATTERY_STATE_LAYOUT_VERSION, 3, 0]),
        Err(BatteryStateWireError::WrongSlotCount {
            expected: slot::COUNT,
            actual: 3
        })
    );
    let too_big = answer(3, 0, i64::from(i32::MAX) + 1, 50, 100);
    assert!(matches!(
        decode_battery_state(&too_big),
        Err(BatteryStateWireError::SlotOutOfRange(_))
    ));
}
