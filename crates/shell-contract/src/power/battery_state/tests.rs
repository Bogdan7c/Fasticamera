//! Подставной источник состояния батареи: ответы по сценарию, счётчик чтений, различимые ошибки.

use super::fake::FakeBatteryStateSource;
use super::{BatteryState, BatteryStateError, BatteryStateSource};
use crate::power::{ChargingState, DeciCelsius, PowerPlug};

fn on_battery() -> BatteryState {
    BatteryState {
        charging: ChargingState::Discharging,
        plug: PowerPlug::Unplugged,
        temperature: Some(DeciCelsius::from_deci_celsius(312)),
        level_percent: Some(64),
    }
}

#[test]
fn the_fake_answers_by_script_then_steadily_and_counts_every_read() {
    let source = FakeBatteryStateSource::always(on_battery());
    let on_charger = BatteryState {
        charging: ChargingState::Charging,
        plug: PowerPlug::Usb,
        ..on_battery()
    };
    source.push_answer(Ok(on_charger));
    source.push_answer(Err(BatteryStateError::NotAttached));

    assert_eq!(source.battery_state_now(), Ok(on_charger), "сначала по сценарию");
    assert_eq!(source.battery_state_now(), Err(BatteryStateError::NotAttached));
    assert_eq!(source.battery_state_now(), Ok(on_battery()), "потом постоянный ответ");
    assert_eq!(source.reads(), 3, "каждое чтение посчитано");
}

#[test]
fn an_unscripted_fake_behaves_like_a_detached_platform() {
    let source = FakeBatteryStateSource::default();
    assert_eq!(source.battery_state_now(), Err(BatteryStateError::NotAttached));
    assert_eq!(source.reads(), 1, "и неудачное чтение — это чтение");
}

#[test]
fn the_three_failure_kinds_stay_distinguishable() {
    let call_failed = BatteryStateError::PlatformCallFailed {
        reason: "binder".to_owned(),
    };
    let malformed = BatteryStateError::Malformed {
        reason: "версия 9".to_owned(),
    };
    let source = FakeBatteryStateSource::always_failing(call_failed.clone());
    assert_eq!(source.battery_state_now(), Err(call_failed.clone()));
    assert_ne!(call_failed, malformed);
    assert_ne!(malformed, BatteryStateError::NotAttached);
    assert!(
        malformed.to_string().contains("версия 9"),
        "причина доходит до текста ошибки"
    );
}
