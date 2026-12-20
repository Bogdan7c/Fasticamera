//! Подставной источник полного показания: ответы по сценарию, счётчик чтений, единица тока, различимые ошибки.

use super::fake::FakeBatterySampleSource;
use super::{BatterySampleSource, BatteryStateError, CurrentNowUnit};
use crate::clock::MonotonicNanos;
use crate::power::{BatteryCurrent, BatterySample, ChargingState, DeciCelsius, MicroAmpHours, MilliVolts, PowerPlug};

fn on_battery(raw_current_microamps: i64) -> BatterySample {
    BatterySample {
        at: MonotonicNanos::from_nanos(1_000),
        current: Some(BatteryCurrent::from_raw_microamps(raw_current_microamps)),
        charge_counter: Some(MicroAmpHours::from_microamp_hours(3_000_000)),
        charging: ChargingState::Discharging,
        plug: PowerPlug::Unplugged,
        temperature: Some(DeciCelsius::from_deci_celsius(312)),
        level_percent: Some(64),
        voltage: Some(MilliVolts::from_millivolts(4_010)),
    }
}

#[test]
fn the_fake_answers_by_script_then_steadily_and_counts_every_read() {
    let source = FakeBatterySampleSource::always(on_battery(-480_000));
    source.push_answer(Ok(on_battery(-500_000)));
    source.push_answer(Err(BatteryStateError::NotAttached));

    assert_eq!(
        source.battery_sample_now(CurrentNowUnit::Milliamps),
        Ok(on_battery(-500_000)),
        "сначала по сценарию"
    );
    assert_eq!(
        source.battery_sample_now(CurrentNowUnit::Milliamps),
        Err(BatteryStateError::NotAttached)
    );
    assert_eq!(
        source.battery_sample_now(CurrentNowUnit::Milliamps),
        Ok(on_battery(-480_000)),
        "потом постоянный ответ"
    );
    assert_eq!(source.reads(), 3, "каждое чтение посчитано");
}

#[test]
fn the_fake_remembers_which_current_unit_the_consumer_asked_for() {
    let source = FakeBatterySampleSource::always(on_battery(-480_000));
    assert_eq!(source.last_requested_unit(), None, "пока не читали — единицы нет");

    source.battery_sample_now(CurrentNowUnit::Microamps).expect("ответ");
    assert_eq!(source.last_requested_unit(), Some(CurrentNowUnit::Microamps));
    source.battery_sample_now(CurrentNowUnit::Milliamps).expect("ответ");
    assert_eq!(source.last_requested_unit(), Some(CurrentNowUnit::Milliamps));
}

#[test]
fn a_source_without_an_answer_says_the_platform_is_not_attached_and_failures_stay_distinct() {
    let silent = FakeBatterySampleSource::default();
    assert_eq!(
        silent.battery_sample_now(CurrentNowUnit::Milliamps),
        Err(BatteryStateError::NotAttached)
    );

    let broken = FakeBatterySampleSource::always_failing(BatteryStateError::PlatformCallFailed {
        reason: "binder".to_owned(),
    });
    assert_eq!(
        broken.battery_sample_now(CurrentNowUnit::Milliamps),
        Err(BatteryStateError::PlatformCallFailed {
            reason: "binder".to_owned()
        })
    );
    broken.set_steady(Err(BatteryStateError::Malformed {
        reason: "слотов 3".to_owned(),
    }));
    assert!(matches!(
        broken.battery_sample_now(CurrentNowUnit::Milliamps),
        Err(BatteryStateError::Malformed { .. })
    ));
}
