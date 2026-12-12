//! Описание записи видео для заголовка журнала (`header`) и конца записи.
//!
//! Журнал не знает устройства систем: приложение само собирает эти значения при старте записи.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::clock::boottime_ns;
use crate::record::{ChargingState, PowerSource, ThermalLevel};

/// Сборка приложения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppInfo {
    pub version: String,
    /// `debug` или `release`.
    pub build_type: String,
}

/// Устройство.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceInfo {
    pub model: String,
}

/// Режим съёмки, к которому относится журнал. Фото появится вместе со своей записью журнала.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingMode {
    Video,
}

/// Параметры записываемого видео.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VideoInfo {
    /// Имя видеофайла; по нему называется файл журнала (без расширения).
    pub file_name: String,
    pub container: String,
    pub muxer_backend: String,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub codec: String,
    pub dynamic_range: String,
    pub stabilization: String,
}

/// Снимок настроек приложения на момент старта записи: имя настройки → значение.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(transparent)]
pub struct SettingsSnapshot(BTreeMap<String, Value>);

impl SettingsSnapshot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Добавляет текстовую настройку.
    pub fn with_text(mut self, name: &str, value: &str) -> Self {
        self.0.insert(name.to_owned(), Value::from(value));
        self
    }

    /// Добавляет числовую настройку.
    pub fn with_number(mut self, name: &str, value: i64) -> Self {
        self.0.insert(name.to_owned(), Value::from(value));
        self
    }

    /// Добавляет настройку-переключатель.
    pub fn with_flag(mut self, name: &str, value: bool) -> Self {
        self.0.insert(name.to_owned(), Value::from(value));
        self
    }
}

/// Питание на момент старта записи (`header.power_at_start`): по образцу `thermal_at_start`. Запись, целиком
/// снятая на одном состоянии питания, иначе не несла бы его вовсе: `power_sample` пишется только по показаниям.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PowerAtStart {
    pub charging: ChargingState,
    pub power_source: PowerSource,
    /// Температура батареи, десятые доли °C.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_temp_dc: Option<i16>,
    /// Заряд батареи, %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_level_pct: Option<u8>,
}

/// Режим подсказки системе (ADPF) на эту запись (`header.performance_hint`): инструмент на ПК отличает
/// «подсказка выключена» от «слой выключен».
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PerformanceHintMode {
    /// Подсказка не отправляется.
    Off,
    /// Подсказка по длительности шага видео.
    VideoStep {
        /// Доля периода кадра, взятая целью шага.
        target_fraction: f32,
    },
}

/// Всё, что журнал берёт у приложения при старте записи.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordingJournalStart {
    pub app: AppInfo,
    pub device: DeviceInfo,
    pub mode: RecordingMode,
    pub video: VideoInfo,
    pub settings: SettingsSnapshot,
    /// Уровень нагрева на момент старта записи (`header.thermal_at_start`). `None` — приложение ещё не получило
    /// ни одного показания: поле в заголовке не пишется. Запись целиком на одном уровне иначе не несла бы
    /// уровня вовсе: `thermal_changed` пишется только при смене.
    pub thermal_at_start: Option<ThermalLevel>,
    /// Питание на момент старта записи (`header.power_at_start`). `None` — показаний ещё не было: поле не пишется.
    pub power_at_start: Option<PowerAtStart>,
    /// Режим подсказки системе на эту запись (`header.performance_hint`). `None` — приложение не сообщило:
    /// поле не пишется.
    pub performance_hint: Option<PerformanceHintMode>,
}

/// Конец записи; несёт момент окончания (`footer.ended_ns`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingJournalEnd {
    ended_ns: u64,
}

impl RecordingJournalEnd {
    /// Запись закончилась сейчас.
    pub fn now() -> Self {
        Self {
            ended_ns: boottime_ns(),
        }
    }

    /// Запись закончилась в заданный момент шкалы BOOTTIME, нс.
    pub fn at(ended_ns: u64) -> Self {
        Self { ended_ns }
    }

    pub(crate) fn ended_ns(self) -> u64 {
        self.ended_ns
    }
}
