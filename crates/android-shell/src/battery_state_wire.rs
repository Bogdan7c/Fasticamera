//! Раскладка ЛЁГКОГО чтения состояния батареи Kotlin → Rust и её разбор в [`BatteryState`].
//!
//! `ShellPlatform.readBatteryState()` отдаёт `LongArray` из липкого `ACTION_BATTERY_CHANGED` и только из него:
//! без `getLongProperty` (ток, счётчик заряда) и без `isCharging()` — это отдельные вызовы системы, они нужны
//! замеру тока, а не журналу «чёрный ящик». Раскладка отдельная от `battery_snapshot` (там тяжёлый снимок для
//! опроса тока): версии двух раскладок живут независимо.
//!
//! Kotlin ничего не толкует: «нет значения» приходит как `Integer.MIN_VALUE` (так `getIntExtra` отвечает при
//! отсутствующем extra). Толкование кодов статуса, питания и уровня — общее с `battery_snapshot`
//! (`charging_state`, `power_plug`, `level_percent`), чтобы два пути не разошлись.
//!
//! Без `isCharging()` «заряжается» определяется только по `EXTRA_STATUS`: вендорский отстающий статус здесь
//! не поправляется, и это приемлемо для журнала (он наблюдает, а не решает допуск замера).

use shell_contract::power::{BatteryState, DeciCelsius};

use crate::battery_snapshot::{BatterySnapshotError, charging_state, int_value, level_percent, power_plug};

/// Версия раскладки; Kotlin кладёт её в слот 0 (`ShellPlatform.BATTERY_STATE_LAYOUT_VERSION`).
pub const BATTERY_STATE_LAYOUT_VERSION: i64 = 1;

/// Номера слотов `LongArray` — контракт с `ShellPlatform.readBatteryState()`.
pub mod slot {
    /// Версия раскладки.
    pub const LAYOUT_VERSION: usize = 0;
    /// `EXTRA_STATUS` (`BATTERY_STATUS_*`).
    pub const STATUS: usize = 1;
    /// `EXTRA_PLUGGED` (0 — батарея, `BATTERY_PLUGGED_*`).
    pub const PLUGGED: usize = 2;
    /// `EXTRA_TEMPERATURE`, десятые °C.
    pub const TEMPERATURE_DECI_CELSIUS: usize = 3;
    /// `EXTRA_LEVEL`.
    pub const LEVEL: usize = 4;
    /// `EXTRA_SCALE` (максимум уровня).
    pub const SCALE: usize = 5;
    /// Сколько слотов в ответе.
    pub const COUNT: usize = 6;
}

/// Почему ответ Kotlin не разобран.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BatteryStateWireError {
    #[error("в ответе {actual} слотов, ожидалось {expected}")]
    WrongSlotCount { expected: usize, actual: usize },
    #[error("версия раскладки ответа {actual}, ожидалась {expected}")]
    UnsupportedLayoutVersion { expected: i64, actual: i64 },
    /// Слот, который в Java `int`, не помещается в `i32` (раскладка Kotlin и Rust разошлась).
    #[error(transparent)]
    SlotOutOfRange(#[from] BatterySnapshotError),
}

impl BatteryStateWireError {
    /// Ошибка длины для вызывающего, который проверил длину массива до копирования.
    pub fn wrong_slot_count(actual: usize) -> Self {
        Self::WrongSlotCount {
            expected: slot::COUNT,
            actual,
        }
    }
}

/// Разбирает ответ `ShellPlatform.readBatteryState()`.
pub fn decode_battery_state(slots: &[i64]) -> Result<BatteryState, BatteryStateWireError> {
    let slots: &[i64; slot::COUNT] = slots
        .try_into()
        .map_err(|_| BatteryStateWireError::wrong_slot_count(slots.len()))?;
    let version = slots[slot::LAYOUT_VERSION];
    if version != BATTERY_STATE_LAYOUT_VERSION {
        return Err(BatteryStateWireError::UnsupportedLayoutVersion {
            expected: BATTERY_STATE_LAYOUT_VERSION,
            actual: version,
        });
    }
    let status = int_value(slots[slot::STATUS], "status")?;
    let plugged = int_value(slots[slot::PLUGGED], "plugged")?;
    let temperature = int_value(slots[slot::TEMPERATURE_DECI_CELSIUS], "temperature")?;
    let level = int_value(slots[slot::LEVEL], "level")?;
    let scale = int_value(slots[slot::SCALE], "scale")?;
    Ok(BatteryState {
        // `isCharging()` не спрашивается (см. модуль): второе мнение платформы тут отсутствует.
        charging: charging_state(status, false),
        plug: power_plug(plugged),
        temperature: temperature.map(DeciCelsius::from_deci_celsius),
        level_percent: level_percent(level, scale),
    })
}

#[cfg(test)]
#[path = "battery_state_wire_tests.rs"]
mod tests;
