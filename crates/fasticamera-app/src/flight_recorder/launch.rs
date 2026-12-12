//! Секция `flight_recorder` конфига запуска: каталог журналов, переопределения настроек журнала и
//! переопределение тумблера на один запуск (решение E16 плана `flight-recorder`).
//!
//! Kotlin (`NativeConfig.toJson`) шлёт каталог (`getExternalFilesDir(null)/flight-recorder`) и, если дан параметр
//! запуска `-e flight_recorder on|off`, поле `launch_override`. Остальные поля (размеры очереди, периоды) агент
//! может добавить в JSON вручную: умолчания живут в `frame-journal` (`JournalConfig`), здесь их не дублируем.
//!
//! Разбор строгий: лишнее поле — ошибка (`deny_unknown_fields`), неверное значение отвергает запуск с ИМЕНЕМ
//! поля. Поэтому `launch_override` читается строкой и проверяется здесь: serde на неизвестный вариант enum имени
//! поля не называет.

use std::path::PathBuf;

use frame_journal::{ConfigError, JournalConfig, JournalDesired, LayerSet};
use serde::Deserialize;
use settings_contract::FlightRecorderSwitch;

/// Переопределение тумблера на ОДИН запуск: сильнее настройки, в `settings.json` не пишется (прецедент —
/// `exposure_controller` в `app_settings/startup.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchOverride {
    /// Журнал включён независимо от настройки.
    On,
    /// Журнал выключен независимо от настройки.
    Off,
}

/// Форма секции в JSON. Все поля необязательны: нет секции — журнал недоступен (нет каталога), камера работает.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FlightRecorderSection {
    /// Каталог журналов (внешняя папка приложения + `/flight-recorder`).
    pub directory: Option<String>,
    /// `on` | `off`; нет поля — решает настройка.
    pub launch_override: Option<String>,
    /// Имена слоёв, включаемых вместе с журналом (E16). Неизвестное имя отвергает запуск.
    pub layers: Vec<String>,
    /// Переопределения `JournalConfig` (умолчания — в `frame-journal`).
    pub queue_capacity: Option<usize>,
    pub drain_interval_ms: Option<u64>,
    pub flush_interval_ms: Option<u64>,
    pub prehistory_ms: Option<u64>,
    pub prehistory_max_records: Option<usize>,
    pub command_timeout_ms: Option<u64>,
}

/// Почему секция не годится. Каждое сообщение называет поле, как оно записано в JSON.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FlightRecorderConfigError {
    #[error("flight_recorder.directory: пустая строка")]
    BlankDirectory,
    #[error("flight_recorder.launch_override = {value:?}: допустимо только `on` или `off`")]
    UnknownLaunchOverride { value: String },
    #[error("flight_recorder.layers: неизвестный слой {name:?}")]
    UnknownLayer { name: String },
    #[error("flight_recorder: {0}")]
    Journal(#[from] ConfigError),
}

/// Проверенная секция: то, что нужно приложению для запуска службы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlightRecorderLaunch {
    directory: Option<PathBuf>,
    journal: JournalConfig,
    layers: LayerSet,
    launch_override: Option<LaunchOverride>,
}

impl Default for FlightRecorderLaunch {
    /// Секции нет: каталога нет, журнал недоступен.
    fn default() -> Self {
        Self {
            directory: None,
            journal: JournalConfig::default(),
            layers: LayerSet::empty(),
            launch_override: None,
        }
    }
}

impl FlightRecorderSection {
    /// Проверяет секцию целиком и собирает [`FlightRecorderLaunch`].
    pub fn validate(&self) -> Result<FlightRecorderLaunch, FlightRecorderConfigError> {
        let directory = match self.directory.as_deref() {
            None => None,
            Some(text) if text.trim().is_empty() => return Err(FlightRecorderConfigError::BlankDirectory),
            Some(text) => Some(PathBuf::from(text)),
        };
        let launch_override = match self.launch_override.as_deref() {
            None => None,
            Some("on") => Some(LaunchOverride::On),
            Some("off") => Some(LaunchOverride::Off),
            Some(other) => {
                return Err(FlightRecorderConfigError::UnknownLaunchOverride {
                    value: other.to_owned(),
                });
            }
        };
        let layers = LayerSet::from_names(self.layers.iter().map(String::as_str))
            .map_err(|unknown| FlightRecorderConfigError::UnknownLayer { name: unknown.0 })?;
        let journal = self.journal_config();
        journal.validate()?;
        Ok(FlightRecorderLaunch {
            directory,
            journal,
            layers,
            launch_override,
        })
    }

    /// Настройки журнала: умолчания `frame-journal` с наложенными полями секции.
    fn journal_config(&self) -> JournalConfig {
        let defaults = JournalConfig::default();
        JournalConfig {
            queue_capacity: self.queue_capacity.unwrap_or(defaults.queue_capacity),
            drain_interval_ms: self.drain_interval_ms.unwrap_or(defaults.drain_interval_ms),
            flush_interval_ms: self.flush_interval_ms.unwrap_or(defaults.flush_interval_ms),
            prehistory_ms: self.prehistory_ms.unwrap_or(defaults.prehistory_ms),
            prehistory_max_records: self.prehistory_max_records.unwrap_or(defaults.prehistory_max_records),
            command_timeout_ms: self.command_timeout_ms.unwrap_or(defaults.command_timeout_ms),
        }
    }
}

impl FlightRecorderLaunch {
    /// Каталог журналов; `None` — Kotlin его не прислал (журнал недоступен).
    pub fn directory(&self) -> Option<&std::path::Path> {
        self.directory.as_deref()
    }

    /// Настройки журнала для службы.
    pub fn journal_config(&self) -> &JournalConfig {
        &self.journal
    }

    /// Переопределение тумблера на этот запуск.
    pub fn launch_override(&self) -> Option<LaunchOverride> {
        self.launch_override
    }

    /// Желаемое состояние журнала: переопределение запуска сильнее настройки. Слои берутся из конфига запуска
    /// (в настройках слоёв пока нет, FR17).
    pub fn desired_for(&self, setting: FlightRecorderSwitch) -> JournalDesired {
        let enabled = match self.launch_override {
            Some(LaunchOverride::On) => true,
            Some(LaunchOverride::Off) => false,
            None => setting.is_on(),
        };
        if enabled {
            JournalDesired::enabled(self.layers)
        } else {
            JournalDesired::disabled()
        }
    }
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
