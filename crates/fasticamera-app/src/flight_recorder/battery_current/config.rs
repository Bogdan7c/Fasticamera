//! Подсекция `flight_recorder.battery_current` конфига запуска: как часто журнал читает ток батареи.
//!
//! Единица и знак тока — свойство устройства, а не журнала: их задаёт уже существующая секция
//! `camera.scenarios.power` (`current_now_unit`, `discharge_sign`), второй копии здесь нет
//! ([`super::DeviceCurrentConvention`]). Здесь только период.
//!
//! Форма JSON (поле необязательно): `{"battery_current": {"period_ms": 1000}}`.

use std::time::Duration;

use serde::Deserialize;

/// Умолчание: ток читается раз в секунду (так решено в плане `flight-recorder`, раздел «Доприёмка `sim-04`»:
/// окна сравнения — единицы секунд, `dumpsys battery` с периодом 10–20 с для них негоден).
const DEFAULT_PERIOD_MS: u64 = 1000;
/// Нижний предел периода: чаще — это нагрузка на binder, которая сама меняет измеряемый ток.
const MIN_PERIOD_MS: u64 = 100;
/// Верхний предел периода: реже раза в минуту окна записи (десятки секунд) не получили бы ни одного отсчёта.
const MAX_PERIOD_MS: u64 = 60_000;

/// Форма подсекции в JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BatteryCurrentSection {
    /// Период чтения тока, мс.
    pub period_ms: Option<u64>,
}

/// Почему подсекция не годится: сообщение называет поле, как оно записано в JSON.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BatteryCurrentConfigError {
    #[error("flight_recorder.battery_current.{field} = {value}: допустимо от {min} до {max}")]
    OutOfRange {
        field: &'static str,
        value: u64,
        min: u64,
        max: u64,
    },
}

/// Проверенные настройки чтения тока.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryCurrentConfig {
    period: Duration,
}

impl Default for BatteryCurrentConfig {
    fn default() -> Self {
        Self {
            period: Duration::from_millis(DEFAULT_PERIOD_MS),
        }
    }
}

impl BatteryCurrentConfig {
    /// Период чтения тока.
    pub fn period(&self) -> Duration {
        self.period
    }
}

impl BatteryCurrentSection {
    /// Проверяет границы и накладывает поля на умолчания.
    pub fn validate(&self) -> Result<BatteryCurrentConfig, BatteryCurrentConfigError> {
        let Some(period_ms) = self.period_ms else {
            return Ok(BatteryCurrentConfig::default());
        };
        if !(MIN_PERIOD_MS..=MAX_PERIOD_MS).contains(&period_ms) {
            return Err(BatteryCurrentConfigError::OutOfRange {
                field: "period_ms",
                value: period_ms,
                min: MIN_PERIOD_MS,
                max: MAX_PERIOD_MS,
            });
        }
        Ok(BatteryCurrentConfig {
            period: Duration::from_millis(period_ms),
        })
    }
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
