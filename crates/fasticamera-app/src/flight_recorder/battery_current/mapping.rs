//! Перевод показания оболочки ([`BatterySample`]) в запись журнала `battery_current`.
//!
//! Единственное место, где ток, напряжение и соглашение о знаке превращаются в поля записи. Типы журнала не знают
//! оболочки, оболочка не знает журнала, поэтому каждое соответствие — явный `match` без `_`: новый вариант на любой
//! стороне ломает сборку здесь, а не молча попадает в `unknown`. Состояние зарядки, источник питания и температура
//! переводятся теми же функциями, что у `power_sample` ([`super::super::environment_mapping`]): второй копии нет.
//!
//! «Нет значения» не выдумывается: платформа не дала ток — поля нет (а не 0 мкА).

use frame_journal::record::{BatteryCurrentRecord, CurrentSignConvention};
use shell_contract::power::{BatteryCurrent, BatterySample, DischargeSign, MilliVolts};

use super::super::environment_mapping::{battery_temp_dc_of, charging_state_of, power_source_of};

/// Соглашение о знаке тока в словаре журнала.
pub fn sign_convention_of(sign: DischargeSign) -> CurrentSignConvention {
    match sign {
        DischargeSign::NegativeWhenDischarging => CurrentSignConvention::NegativeWhenDischarging,
        DischargeSign::PositiveWhenDischarging => CurrentSignConvention::PositiveWhenDischarging,
    }
}

/// Запись `battery_current` по показанию батареи.
///
/// `declared_sign` — соглашение о знаке, если оно известно приложению (конфиг устройства). Ток записывается КАК ОТДАЛА
/// ПЛАТФОРМА (мкА, знак вендора): приложение его не «исправляет». Соглашение пишется только вместе с током, которого
/// оно касается.
pub fn battery_current_of(sample: &BatterySample, declared_sign: Option<DischargeSign>) -> BatteryCurrentRecord {
    let current_ua = sample.current.map(BatteryCurrent::raw_microamps);
    BatteryCurrentRecord {
        current_ua,
        discharge_sign: current_ua.and(declared_sign).map(sign_convention_of),
        voltage_mv: sample.voltage.map(MilliVolts::millivolts),
        battery_temp_dc: sample.temperature.and_then(battery_temp_dc_of),
        charging: charging_state_of(sample.charging),
        power_source: power_source_of(sample.plug),
    }
}

#[cfg(test)]
#[path = "mapping_tests.rs"]
mod tests;
