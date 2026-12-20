//! Секция `flight_recorder` конфига запуска: каталог журналов, переопределения настроек журнала и
//! переопределения тумблера, слоёв и сетки зон сводки на один запуск (решение E16 плана `flight-recorder`).
//!
//! Kotlin (`NativeConfig.toJson`) шлёт каталог (`getExternalFilesDir(null)/flight-recorder`) и, если даны параметры
//! запуска, поля `launch_override` (`-e flight_recorder on|off`), `layers` (`-e flight_recorder_layers all|none|a,b`)
//! `summary_grid_side` (`-e flight_recorder_grid 4|8|16`) и `warp_grid` (`-e flight_recorder_warp_grid
//! full|summary_only`). Каждое переопределение сильнее настройки владельца
//! и в `settings.json` не пишется: смоук-прогон агента идёт с `settings_memory none`, и это единственный путь
//! задать слои без нажатий на экране. Остальные поля (размеры очередей, периоды) агент может добавить в JSON
//! вручную: умолчания живут в `frame-journal` (`JournalConfig`), здесь их не дублируем.
//!
//! Разбор строгий: лишнее поле — ошибка (`deny_unknown_fields`), неверное значение отвергает запуск с ИМЕНЕМ
//! поля. Поэтому `launch_override` читается строкой и проверяется здесь: serde на неизвестный вариант enum имени
//! поля не называет.

use std::path::PathBuf;

use frame_journal::{
    ConfigError, JournalConfig, JournalDesired, JournalSummaryGrid, LayerSet, SummaryGridError, SummaryGridSide,
    WarpGridDetail,
};
use serde::Deserialize;
use settings_contract::DebugSettings;

use super::battery_current::{BatteryCurrentConfig, BatteryCurrentConfigError, BatteryCurrentSection};
use super::debug_mapping::desired_from;
use super::launch_environment::{EnvironmentConfig, EnvironmentConfigError, EnvironmentSection};

/// Переопределение тумблера на ОДИН запуск: сильнее настройки, в `settings.json` не пишется (прецедент —
/// `exposure_controller` в `app_settings/startup.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchOverride {
    /// Журнал включён независимо от настройки.
    On,
    /// Журнал выключен независимо от настройки.
    Off,
}

/// Слои на ОДИН запуск: сильнее набора слоёв из настроек, в `settings.json` не пишется.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchLayers {
    /// Все слои журнала, включая появившиеся позже (`"all"`).
    All,
    /// Ни одного слоя: пишется только основа (`"none"`).
    None,
    /// Ровно названные слои (список имён).
    Named(LayerSet),
}

impl LaunchLayers {
    /// Слои журнала, которые это переопределение включает.
    fn layer_set(self) -> LayerSet {
        match self {
            Self::All => LayerSet::all(),
            Self::None => LayerSet::empty(),
            Self::Named(set) => set,
        }
    }
}

/// Поле `layers` в JSON: слово `"all"`/`"none"` или список имён слоёв. Тип отдельный, чтобы ошибка формы
/// называла поле (serde на неподходящую форму untagged-типа иначе молчит об имени поля).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(
    untagged,
    expecting = "flight_recorder.layers: ожидалось \"all\", \"none\" или список имён слоёв"
)]
pub enum LayersField {
    /// Слово: `all` или `none`.
    Keyword(String),
    /// Список имён слоёв.
    Names(Vec<String>),
}

/// Форма секции в JSON. Все поля необязательны: нет секции — журнал недоступен (нет каталога), камера работает.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FlightRecorderSection {
    /// Каталог журналов (внешняя папка приложения + `/flight-recorder`).
    pub directory: Option<String>,
    /// `on` | `off`; нет поля — решает настройка.
    pub launch_override: Option<String>,
    /// Слои на этот запуск (E16): `"all"`, `"none"` или список имён. Нет поля — решают настройки. Неизвестное
    /// имя или слово отвергает запуск.
    pub layers: Option<LayersField>,
    /// Сторона сетки зон сводки на этот запуск (4, 8, 16, 32…); нет поля — решает настройка. Не больше
    /// `summary_grid_max_side`.
    pub summary_grid_side: Option<u32>,
    /// Подробность сетки искажения стабилизатора на этот запуск (E16, FR30): `"full"` или `"summary_only"`; нет поля —
    /// решает настройка. Читается строкой и проверяется здесь, чтобы ошибка называла поле.
    pub warp_grid: Option<String>,
    /// Переопределения `JournalConfig` (умолчания — в `frame-journal`).
    pub queue_capacity: Option<usize>,
    pub drain_interval_ms: Option<u64>,
    pub flush_interval_ms: Option<u64>,
    pub prehistory_ms: Option<u64>,
    pub prehistory_max_records: Option<usize>,
    pub command_timeout_ms: Option<u64>,
    pub summary_grid_max_side: Option<u32>,
    pub summary_queue_capacity: Option<usize>,
    pub stabilization_queue_capacity: Option<usize>,
    /// Ёмкость полосы `processing` слоёв `denoise` и `processing_zoom` (сессия 04, E38).
    pub processing_queue_capacity: Option<usize>,
    /// Ёмкость полосы `three_a` слоёв `exposure`, `white` и `focus` (сессия 05, E38).
    pub three_a_queue_capacity: Option<usize>,
    /// Настройки выборки питания и батареи (подсекция `environment`).
    pub environment: EnvironmentSection,
    /// Настройки чтения тока батареи (подсекция `battery_current`).
    pub battery_current: BatteryCurrentSection,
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
    #[error("flight_recorder.layers = {value:?}: слово допустимо только `all` или `none`, иначе список имён слоёв")]
    UnknownLayersKeyword { value: String },
    #[error("flight_recorder.warp_grid = {value:?}: допустимо только `full` или `summary_only`")]
    UnknownWarpGrid { value: String },
    #[error("flight_recorder.summary_grid_side: {0}")]
    SummaryGridSide(#[from] SummaryGridError),
    #[error("flight_recorder.summary_grid_side = {side} больше предела summary_grid_max_side = {max}")]
    SummaryGridSideAboveLimit { side: u32, max: u32 },
    #[error(
        "camera_screen.screen.settings_page.summary_grid_choices содержит сторону {choice}, а предел журнала \
         flight_recorder.summary_grid_max_side = {max}: страница предложила бы сетку, которую журнал урежет"
    )]
    SummaryGridChoiceAboveLimit { choice: u8, max: u32 },
    #[error("flight_recorder: {0}")]
    Journal(#[from] ConfigError),
    #[error(transparent)]
    Environment(#[from] EnvironmentConfigError),
    #[error(transparent)]
    BatteryCurrent(#[from] BatteryCurrentConfigError),
}

/// Проверенная секция: то, что нужно приложению для запуска службы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlightRecorderLaunch {
    directory: Option<PathBuf>,
    journal: JournalConfig,
    layers_override: Option<LaunchLayers>,
    summary_grid_override: Option<SummaryGridSide>,
    warp_grid_override: Option<WarpGridDetail>,
    launch_override: Option<LaunchOverride>,
    environment: EnvironmentConfig,
    battery_current: BatteryCurrentConfig,
}

impl Default for FlightRecorderLaunch {
    /// Секции нет: каталога нет, журнал недоступен.
    fn default() -> Self {
        Self {
            directory: None,
            journal: JournalConfig::default(),
            layers_override: None,
            summary_grid_override: None,
            warp_grid_override: None,
            launch_override: None,
            environment: EnvironmentConfig::default(),
            battery_current: BatteryCurrentConfig::default(),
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
        let layers_override = self.layers_override()?;
        let journal = self.journal_config();
        journal.validate()?;
        let summary_grid_override = self.summary_grid_override(&journal)?;
        let warp_grid_override = self.warp_grid_override()?;
        let environment = self.environment.validate()?;
        let battery_current = self.battery_current.validate()?;
        Ok(FlightRecorderLaunch {
            directory,
            journal,
            layers_override,
            summary_grid_override,
            warp_grid_override,
            launch_override,
            environment,
            battery_current,
        })
    }

    /// Поле `layers` как переопределение слоёв: слово `all`/`none` или список известных имён.
    fn layers_override(&self) -> Result<Option<LaunchLayers>, FlightRecorderConfigError> {
        match &self.layers {
            None => Ok(None),
            Some(LayersField::Keyword(word)) => match word.as_str() {
                "all" => Ok(Some(LaunchLayers::All)),
                "none" => Ok(Some(LaunchLayers::None)),
                other => Err(FlightRecorderConfigError::UnknownLayersKeyword {
                    value: other.to_owned(),
                }),
            },
            Some(LayersField::Names(names)) => LayerSet::from_names(names.iter().map(String::as_str))
                .map(|set| Some(LaunchLayers::Named(set)))
                .map_err(|unknown| FlightRecorderConfigError::UnknownLayer { name: unknown.0 }),
        }
    }

    /// Поле `warp_grid` как подробность сетки искажения: `full` или `summary_only`, иное слово отвергает запуск.
    fn warp_grid_override(&self) -> Result<Option<WarpGridDetail>, FlightRecorderConfigError> {
        match self.warp_grid.as_deref() {
            None => Ok(None),
            Some("full") => Ok(Some(WarpGridDetail::Full)),
            Some("summary_only") => Ok(Some(WarpGridDetail::SummaryOnly)),
            Some(other) => Err(FlightRecorderConfigError::UnknownWarpGrid {
                value: other.to_owned(),
            }),
        }
    }

    /// Поле `summary_grid_side` как сторона сетки: в пределах журнала и не больше `summary_grid_max_side`
    /// (служба молча урезала бы сетку, а агенту нужен отказ с причиной, а не прогон с другой сеткой).
    fn summary_grid_override(
        &self,
        journal: &JournalConfig,
    ) -> Result<Option<SummaryGridSide>, FlightRecorderConfigError> {
        let Some(side) = self.summary_grid_side else {
            return Ok(None);
        };
        let checked = SummaryGridSide::new(side)?;
        if side > journal.summary_grid_max_side {
            return Err(FlightRecorderConfigError::SummaryGridSideAboveLimit {
                side,
                max: journal.summary_grid_max_side,
            });
        }
        Ok(Some(checked))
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
            summary_grid_max_side: self.summary_grid_max_side.unwrap_or(defaults.summary_grid_max_side),
            summary_queue_capacity: self.summary_queue_capacity.unwrap_or(defaults.summary_queue_capacity),
            stabilization_queue_capacity: self
                .stabilization_queue_capacity
                .unwrap_or(defaults.stabilization_queue_capacity),
            processing_queue_capacity: self
                .processing_queue_capacity
                .unwrap_or(defaults.processing_queue_capacity),
            three_a_queue_capacity: self.three_a_queue_capacity.unwrap_or(defaults.three_a_queue_capacity),
        }
    }
}

impl FlightRecorderLaunch {
    /// Согласование двух конфигов (на стыке crate-ов, как другие кросс-проверки `RuntimeConfig`): каждая сторона сетки,
    /// которую страница Debug предлагает владельцу, обязана влезать в предел журнала. Иначе владелец выбрал бы
    /// сетку, а служба молча урезала её.
    pub fn check_summary_grid_choices(&self, choices: &[u8]) -> Result<(), FlightRecorderConfigError> {
        let max = self.journal.summary_grid_max_side;
        match choices.iter().copied().find(|choice| u32::from(*choice) > max) {
            Some(choice) => Err(FlightRecorderConfigError::SummaryGridChoiceAboveLimit { choice, max }),
            None => Ok(()),
        }
    }

    /// Каталог журналов; `None` — Kotlin его не прислал (журнал недоступен).
    pub fn directory(&self) -> Option<&std::path::Path> {
        self.directory.as_deref()
    }

    /// Настройки журнала для службы.
    pub fn journal_config(&self) -> &JournalConfig {
        &self.journal
    }

    /// Настройки выборки питания и батареи.
    pub fn environment(&self) -> &EnvironmentConfig {
        &self.environment
    }

    /// Настройки чтения тока батареи.
    pub fn battery_current(&self) -> &BatteryCurrentConfig {
        &self.battery_current
    }

    /// Переопределение тумблера на этот запуск.
    pub fn launch_override(&self) -> Option<LaunchOverride> {
        self.launch_override
    }

    /// Желаемое состояние журнала. Каждое переопределение запуска (тумблер, слои, сетка) сильнее настройки
    /// владельца и действует независимо от остальных: можно задать только сетку, а слои оставить настройкам.
    /// Подробность сетки искажения (`warp_grid`) тоже независима: ни слой, ни сетка зон её не задают.
    ///
    /// Включённый тумблер «RAW Scene» включает журнал ВСЕГДА (FR43, FR70): сцена без журнала не сверяется с кадрами,
    /// поэтому переопределение запуска `Off` его не выключает. Вызывающий передаёт настройки с ДЕЙСТВУЮЩИМ
    /// тумблером сцены (закреп запуска `raw_scene` уже подставлен, см. `LaunchPins::debug_over`): тумблер, закреплённый
    /// запуском в `off`, сцену не включает. `Off` по-прежнему сильнее тумблера «Flight Recorder» в настройках, а явное
    /// `On` включает журнал и без сцены.
    pub fn desired_for(&self, settings: DebugSettings) -> JournalDesired {
        let enabled = settings.raw_scene.is_on()
            || match self.launch_override {
                Some(LaunchOverride::On) => true,
                Some(LaunchOverride::Off) => false,
                None => settings.flight_recorder.is_on(),
            };
        if !enabled {
            return JournalDesired::disabled();
        }
        let from_settings = desired_from(settings);
        let layers = self
            .layers_override
            .map_or(from_settings.layers, LaunchLayers::layer_set);
        let summary_grid = self
            .summary_grid_override
            .map_or(from_settings.summary_grid, JournalSummaryGrid::square);
        let warp_grid = self.warp_grid_override.unwrap_or(from_settings.warp_grid);
        JournalDesired::enabled(layers)
            .with_summary_grid(summary_grid)
            .with_warp_grid(warp_grid)
    }
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
