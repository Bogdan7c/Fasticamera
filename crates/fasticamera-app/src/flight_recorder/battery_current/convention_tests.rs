//! Правила устройства берутся из секции замера тока `camera.scenarios.power`, а не из второй копии настроек.

use shell_contract::power::{CurrentNowUnit, DischargeSign};

use super::DeviceCurrentConvention;
use crate::power_measurement::config::{DischargeSignSetting, PowerMeasurementConfig};

#[test]
fn the_default_power_config_means_milliamps_with_an_undeclared_sign() {
    let convention = DeviceCurrentConvention::from_power_config(&PowerMeasurementConfig::default());
    assert_eq!(
        convention.unit,
        CurrentNowUnit::Milliamps,
        "OnePlus 11 отдаёт миллиамперы"
    );
    assert_eq!(convention.declared_sign, None, "detect — запись знак не объявляет");
}

#[test]
fn a_sign_fixed_in_the_power_config_is_declared_and_the_unit_follows_the_config() {
    let config = PowerMeasurementConfig {
        current_now_unit: CurrentNowUnit::Microamps,
        discharge_sign: DischargeSignSetting::PositiveWhenDischarging,
        ..PowerMeasurementConfig::default()
    };
    let convention = DeviceCurrentConvention::from_power_config(&config);
    assert_eq!(convention.unit, CurrentNowUnit::Microamps);
    assert_eq!(convention.declared_sign, Some(DischargeSign::PositiveWhenDischarging));

    let documented = PowerMeasurementConfig {
        discharge_sign: DischargeSignSetting::NegativeWhenDischarging,
        ..PowerMeasurementConfig::default()
    };
    assert_eq!(
        DeviceCurrentConvention::from_power_config(&documented).declared_sign,
        Some(DischargeSign::NegativeWhenDischarging)
    );
}
