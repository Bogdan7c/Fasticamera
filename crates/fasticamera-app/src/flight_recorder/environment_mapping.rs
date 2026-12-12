//! Перевод словаря оболочки (`shell-contract`) в словарь журнала (`frame-journal`) для питания и батареи.
//!
//! Это ЕДИНСТВЕННОЕ место, где состояние батареи, запас по нагреву и режим подсказки системе превращаются в поля
//! `power_sample`, `header.power_at_start` и `header.performance_hint`. Типы журнала не знают оболочки, оболочка не
//! знает журнала (`shell-contract` — лист), поэтому каждое соответствие записано явным `match` без `_`: новый
//! вариант на любой стороне ломает сборку здесь, а не молча попадает в `unknown`.
//!
//! «Нет значения» не выдумывается: батарею не прочитали — `charging`/`power_source` = `unknown`, число — нет поля
//! (а не нуль: 0 °C и 0 % — настоящие значения).

use frame_journal::PerformanceHintMode;
use frame_journal::PowerAtStart;
use frame_journal::record::{ChargingState, PowerSampleRecord, PowerSource};
use render_loop::config::VideoPerformanceHint;
use shell_contract::power::{BatteryState, ChargingState as ShellCharging, DeciCelsius, PowerPlug};
use shell_contract::thermal::ThermalReading;

use super::thermal::thermal_level_of;

/// Состояние зарядки в словаре журнала.
pub fn charging_state_of(state: ShellCharging) -> ChargingState {
    match state {
        ShellCharging::Charging => ChargingState::Charging,
        ShellCharging::Discharging => ChargingState::Discharging,
        ShellCharging::NotCharging => ChargingState::NotCharging,
        ShellCharging::Full => ChargingState::Full,
        ShellCharging::Unknown => ChargingState::Unknown,
    }
}

/// Источник питания в словаре журнала.
pub fn power_source_of(plug: PowerPlug) -> PowerSource {
    match plug {
        PowerPlug::Unplugged => PowerSource::Unplugged,
        PowerPlug::Ac => PowerSource::Ac,
        PowerPlug::Usb => PowerSource::Usb,
        PowerPlug::Wireless => PowerSource::Wireless,
        PowerPlug::Dock => PowerSource::Dock,
        PowerPlug::Unknown => PowerSource::Unknown,
    }
}

/// Температура батареи в десятых долях °C для журнала. Не помещается в `i16` (±3276,7 °C — так не бывает, это
/// мусор платформы) — `None`: лучше без поля, чем с обрезанным числом.
pub fn battery_temp_dc_of(temperature: DeciCelsius) -> Option<i16> {
    i16::try_from(temperature.deci_celsius()).ok()
}

/// Запись `power_sample` по показанию монитора нагрева и состоянию батареи.
/// `battery = None` — батарею прочитать не удалось: запись всё равно есть (нагрев из показания), батарейные поля
/// «неизвестно».
pub fn power_sample_of(reading: &ThermalReading, battery: Option<&BatteryState>) -> PowerSampleRecord {
    PowerSampleRecord {
        thermal_status: thermal_level_of(reading.status),
        headroom: reading.headroom.measured(),
        battery_temp_dc: battery.and_then(|state| state.temperature).and_then(battery_temp_dc_of),
        charging: battery.map_or(ChargingState::Unknown, |state| charging_state_of(state.charging)),
        power_source: battery.map_or(PowerSource::Unknown, |state| power_source_of(state.plug)),
        battery_level_pct: battery.and_then(|state| state.level_percent),
    }
}

/// Питание для заголовка записи.
pub fn power_at_start_of(state: &BatteryState) -> PowerAtStart {
    PowerAtStart {
        charging: charging_state_of(state.charging),
        power_source: power_source_of(state.plug),
        battery_temp_dc: state.temperature.and_then(battery_temp_dc_of),
        battery_level_pct: state.level_percent,
    }
}

/// Режим подсказки системе (ADPF) для заголовка записи: то, что решил конфиг рендера на эту сборку.
pub fn performance_hint_mode_of(hint: VideoPerformanceHint) -> PerformanceHintMode {
    match hint {
        VideoPerformanceHint::Off => PerformanceHintMode::Off,
        VideoPerformanceHint::VideoStep { target_fraction } => PerformanceHintMode::VideoStep {
            // Доля лежит в [0,3; 1,0] (проверено при создании), f32 хранит её без заметной потери.
            target_fraction: narrow_fraction(target_fraction.get()),
        },
    }
}

/// `f64` → `f32` для доли периода: значение уже в [0,3; 1,0], потеря точности ниже 1e-7 на заголовок не влияет.
#[expect(
    clippy::cast_possible_truncation,
    reason = "доля периода в [0,3; 1,0], f32 хватает с запасом"
)]
fn narrow_fraction(fraction: f64) -> f32 {
    fraction as f32
}

#[cfg(test)]
#[path = "environment_mapping_tests.rs"]
mod tests;
