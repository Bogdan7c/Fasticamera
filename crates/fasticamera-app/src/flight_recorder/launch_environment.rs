//! Подсекция `flight_recorder.environment` конфига запуска: настройки выборки питания и батареи
//! ([`super::environment::EnvironmentSampler`]). Умолчания живут здесь, в одном месте; границы проверяются при
//! разборе секции, и неверное значение отвергает запуск с ИМЕНЕМ поля (как у соседей по секции `flight_recorder`).
//!
//! Форма JSON (все поля необязательны):
//! `{"environment": {"mailbox_capacity": 8, "cache_fresh_monitor_periods": 3,
//! "failure_log_every": 30}}`.

use std::time::Duration;

use serde::Deserialize;

use super::environment::EnvironmentSettings;

/// Умолчание: сколько показаний монитора помещается в ящик потока чтения. Период 2 с, чтение — миллисекунды;
/// восьмёрка переживает долгий вызов системы, но не копит минуты истории.
const DEFAULT_MAILBOX_CAPACITY: usize = 8;
/// Умолчание: во сколько периодов монитора нагрева кэш батареи свежий для заголовка. Пропуск пары опросов не
/// делает кэш негодным, а час простоя — делает: старое состояние в заголовок не попадает.
const DEFAULT_CACHE_FRESH_MONITOR_PERIODS: u32 = 3;
/// Умолчание: каждое какое по счёту повторение сбоя пишется в лог (первое — всегда); при опросе раз в 2 с — раз в минуту.
const DEFAULT_FAILURE_LOG_EVERY: u64 = 30;

/// Пределы значений: за ними — опечатка (лишний ноль), а не замысел.
const MAX_MAILBOX_CAPACITY: usize = 1024;
const MAX_CACHE_FRESH_MONITOR_PERIODS: u32 = 1000;
const MAX_FAILURE_LOG_EVERY: u64 = 1_000_000;

/// Форма подсекции в JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct EnvironmentSection {
    pub mailbox_capacity: Option<usize>,
    pub cache_fresh_monitor_periods: Option<u32>,
    pub failure_log_every: Option<u64>,
}

/// Почему подсекция не годится: каждое сообщение называет поле, как оно записано в JSON.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvironmentConfigError {
    #[error("flight_recorder.environment.{field} = {value}: допустимо от {min} до {max}")]
    OutOfRange {
        field: &'static str,
        value: u64,
        min: u64,
        max: u64,
    },
}

/// Проверенные настройки выборки питания; период монитора добавляется при подключении источника.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvironmentConfig {
    mailbox_capacity: usize,
    cache_fresh_monitor_periods: u32,
    failure_log_every: u64,
}

impl Default for EnvironmentConfig {
    fn default() -> Self {
        Self {
            mailbox_capacity: DEFAULT_MAILBOX_CAPACITY,
            cache_fresh_monitor_periods: DEFAULT_CACHE_FRESH_MONITOR_PERIODS,
            failure_log_every: DEFAULT_FAILURE_LOG_EVERY,
        }
    }
}

impl EnvironmentSection {
    /// Проверяет границы и накладывает поля на умолчания.
    pub fn validate(&self) -> Result<EnvironmentConfig, EnvironmentConfigError> {
        let defaults = EnvironmentConfig::default();
        let mailbox_capacity = match self.mailbox_capacity {
            None => defaults.mailbox_capacity,
            Some(value) => ranged("mailbox_capacity", value as u64, 1, MAX_MAILBOX_CAPACITY as u64)? as usize,
        };
        let cache_fresh_monitor_periods = match self.cache_fresh_monitor_periods {
            None => defaults.cache_fresh_monitor_periods,
            Some(value) => ranged(
                "cache_fresh_monitor_periods",
                u64::from(value),
                1,
                u64::from(MAX_CACHE_FRESH_MONITOR_PERIODS),
            )? as u32,
        };
        let failure_log_every = match self.failure_log_every {
            None => defaults.failure_log_every,
            Some(value) => ranged("failure_log_every", value, 1, MAX_FAILURE_LOG_EVERY)?,
        };
        Ok(EnvironmentConfig {
            mailbox_capacity,
            cache_fresh_monitor_periods,
            failure_log_every,
        })
    }
}

/// Значение в пределах `[min, max]` или ошибка с именем поля.
fn ranged(field: &'static str, value: u64, min: u64, max: u64) -> Result<u64, EnvironmentConfigError> {
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(EnvironmentConfigError::OutOfRange { field, value, min, max })
    }
}

impl EnvironmentConfig {
    /// Каждое какое повторение сбоя пишется в лог (общая настройка всех читателей батареи журнала).
    pub fn failure_log_every(&self) -> u64 {
        self.failure_log_every
    }

    /// Настройки выборки под период монитора нагрева (`shell.thermal_poll_interval_ms`).
    pub fn settings_for(&self, monitor_period: Duration) -> EnvironmentSettings {
        EnvironmentSettings {
            mailbox_capacity: self.mailbox_capacity,
            max_cache_age: monitor_period.saturating_mul(self.cache_fresh_monitor_periods),
            warn_every: self.failure_log_every,
        }
    }
}

#[cfg(test)]
#[path = "launch_environment_tests.rs"]
mod tests;
