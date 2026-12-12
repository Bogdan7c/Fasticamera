//! Перевод питания и батареи в поля журнала: значения доходят без подмены, отсутствие не превращается в ноль.

use frame_journal::PerformanceHintMode;
use frame_journal::record::{ChargingState, PowerSource, ThermalLevel};
use render_loop::config::{VideoPerformanceHint, VideoStepTargetFraction};
use shell_contract::power::{BatteryState, ChargingState as ShellCharging, DeciCelsius, PowerPlug};
use shell_contract::thermal::{ThermalHeadroom, ThermalReading, ThermalStatus};

use super::{battery_temp_dc_of, performance_hint_mode_of, power_at_start_of, power_sample_of};

fn charging_on_usb() -> BatteryState {
    BatteryState {
        charging: ShellCharging::Charging,
        plug: PowerPlug::Usb,
        temperature: Some(DeciCelsius::from_deci_celsius(-15)),
        level_percent: Some(64),
    }
}

fn reading(status: ThermalStatus, headroom: ThermalHeadroom) -> ThermalReading {
    ThermalReading { status, headroom }
}

#[test]
fn the_sample_takes_heat_from_the_monitor_reading_and_the_rest_from_the_battery() {
    let sample = power_sample_of(
        &reading(ThermalStatus::Severe, ThermalHeadroom::Measured(0.75)),
        Some(&charging_on_usb()),
    );
    assert_eq!(sample.thermal_status, ThermalLevel::Severe);
    assert_eq!(sample.headroom, Some(0.75));
    assert_eq!(
        sample.battery_temp_dc,
        Some(-15),
        "отрицательная температура сохраняется"
    );
    assert_eq!(sample.charging, ChargingState::Charging);
    assert_eq!(sample.power_source, PowerSource::Usb);
    assert_eq!(sample.battery_level_pct, Some(64));
}

#[test]
fn an_unavailable_headroom_is_no_field_and_an_unread_battery_is_unknown_not_zero() {
    let sample = power_sample_of(&reading(ThermalStatus::None, ThermalHeadroom::Unavailable), None);
    assert_eq!(sample.thermal_status, ThermalLevel::None);
    assert_eq!(sample.headroom, None, "платформа не дала запас — поля нет");
    assert_eq!(sample.battery_temp_dc, None);
    assert_eq!(sample.battery_level_pct, None);
    assert_eq!(sample.charging, ChargingState::Unknown);
    assert_eq!(sample.power_source, PowerSource::Unknown);
}

#[test]
fn a_battery_without_temperature_and_level_leaves_those_fields_out_but_keeps_the_power_state() {
    let partial = BatteryState {
        temperature: None,
        level_percent: None,
        ..charging_on_usb()
    };
    let sample = power_sample_of(
        &reading(ThermalStatus::Light, ThermalHeadroom::Unavailable),
        Some(&partial),
    );
    assert_eq!(sample.battery_temp_dc, None);
    assert_eq!(sample.battery_level_pct, None);
    assert_eq!(
        sample.charging,
        ChargingState::Charging,
        "состояние питания не потеряно"
    );
    assert_eq!(sample.power_source, PowerSource::Usb);
}

#[test]
fn every_shell_state_has_its_own_journal_state() {
    let charging = [
        (ShellCharging::Charging, ChargingState::Charging),
        (ShellCharging::Discharging, ChargingState::Discharging),
        (ShellCharging::NotCharging, ChargingState::NotCharging),
        (ShellCharging::Full, ChargingState::Full),
        (ShellCharging::Unknown, ChargingState::Unknown),
    ];
    for (shell, journal) in charging {
        let state = BatteryState {
            charging: shell,
            ..charging_on_usb()
        };
        assert_eq!(power_at_start_of(&state).charging, journal, "{shell:?}");
    }
    let plugs = [
        (PowerPlug::Unplugged, PowerSource::Unplugged),
        (PowerPlug::Ac, PowerSource::Ac),
        (PowerPlug::Usb, PowerSource::Usb),
        (PowerPlug::Wireless, PowerSource::Wireless),
        (PowerPlug::Dock, PowerSource::Dock),
        (PowerPlug::Unknown, PowerSource::Unknown),
    ];
    for (plug, source) in plugs {
        let state = BatteryState {
            plug,
            ..charging_on_usb()
        };
        assert_eq!(power_at_start_of(&state).power_source, source, "{plug:?}");
    }
}

#[test]
fn the_header_carries_the_same_numbers_as_the_samples() {
    let at_start = power_at_start_of(&charging_on_usb());
    assert_eq!(at_start.battery_temp_dc, Some(-15));
    assert_eq!(at_start.battery_level_pct, Some(64));
    assert_eq!(at_start.charging, ChargingState::Charging);
    assert_eq!(at_start.power_source, PowerSource::Usb);
}

#[test]
fn a_temperature_outside_i16_is_dropped_instead_of_truncated() {
    assert_eq!(battery_temp_dc_of(DeciCelsius::from_deci_celsius(312)), Some(312));
    assert_eq!(
        battery_temp_dc_of(DeciCelsius::from_deci_celsius(i32::from(i16::MAX) + 1)),
        None
    );
    assert_eq!(battery_temp_dc_of(DeciCelsius::from_deci_celsius(i32::MIN)), None);
}

#[test]
fn the_hint_mode_is_off_or_carries_the_configured_target_fraction() {
    assert_eq!(
        performance_hint_mode_of(VideoPerformanceHint::Off),
        PerformanceHintMode::Off
    );
    let fraction = VideoStepTargetFraction::new(0.5).expect("доля в диапазоне");
    assert_eq!(
        performance_hint_mode_of(VideoPerformanceHint::VideoStep {
            target_fraction: fraction
        }),
        PerformanceHintMode::VideoStep { target_fraction: 0.5 }
    );
}
