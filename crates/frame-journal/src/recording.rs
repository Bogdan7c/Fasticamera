//! Описание записи видео для заголовка журнала (`header`) и конца записи.
//!
//! Журнал не знает устройства систем: приложение само собирает эти значения при старте записи.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use crate::directory::JournalPlacement;
use crate::record::{ChargingState, PowerSource, SceneJournalId, ThermalLevel};

/// Сборка приложения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppInfo {
    pub version: String,
    /// `debug` или `release`.
    pub build_type: String,
}

/// Откуда кадры, если приложение идёт не на камере телефона (`header.simulator`): прогон симулятора на ПК.
/// Журнал о симуляторе ничего не знает: это только строки для человека и инструмента на ПК.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SimulatorRun {
    /// Род источника кадров (например, проигрыватель сцены).
    pub source: String,
    /// Имя играемой сцены.
    pub scene: String,
    /// Подробности построчно, «камера ← сцена». Пустой список в заголовок не пишется.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
}

/// Устройство.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceInfo {
    pub model: String,
}

/// Режим съёмки записи видео. Фото появится вместе со своей записью журнала.
///
/// Вид записи в заголовке (`header.mode`: `video` или `scene`) журнал берёт из ТИПА старта
/// ([`RecordingJournalStart`] — видео, [`SceneJournalStart`] — сцена), а не из этого поля: оно осталось у старта видео
/// ради совместимости и несёт одно значение.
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

    /// Добавляет дробный параметр (порог алгоритма). Не число (NaN, бесконечность) JSON запишет как `null`.
    pub fn with_real(mut self, name: &str, value: f64) -> Self {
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

/// Всё, что журнал берёт у приложения при старте записи видео. Сцена стартует через [`SceneJournalStart`].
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

/// Всё, что журнал берёт у приложения при старте записи сцены (sim-04). Видеофайла нет: журнал лежит прямо в каталоге
/// сцены под именем `<номер сцены>.journal.jsonl` (E85) и очисткой журналов не затрагивается.
///
/// Остальные поля — те же, что у [`RecordingJournalStart`], с тем же смыслом.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneJournalStart {
    pub app: AppInfo,
    pub device: DeviceInfo,
    pub settings: SettingsSnapshot,
    pub thermal_at_start: Option<ThermalLevel>,
    pub power_at_start: Option<PowerAtStart>,
    pub performance_hint: Option<PerformanceHintMode>,
    /// Номер сцены: он же имя файла журнала и каталога сцены, и поле `scene.scene_id` заголовка.
    pub scene_id: SceneJournalId,
    /// Каталог сцены. Его создаёт рекордер сцены до старта журнала: журнал каталог не создаёт, нет каталога — отказ
    /// `Io { stage: CreateFile }`, а не молчаливое появление журнала не там.
    pub scene_directory: PathBuf,
}

/// Что за запись ведёт журнал: видео (с описанием видеофайла) или сцена (с номером). Один вариант — одно описание:
/// «видео и номер сцены разом» или «ни того ни другого» невозможны.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RecordingSubject {
    Video(VideoInfo),
    Scene(SceneJournalId),
    /// Прогон на ПК без видео (`sim-10`): ни видеофайла, ни номера сцены.
    Run,
}

/// Старт записи любого вида в том виде, в котором его знают поток записи и заголовок: общие поля плюс предмет записи и
/// место файла. Собирается из [`RecordingJournalStart`] или [`SceneJournalStart`]; снаружи не виден.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct JournalStartDetails {
    pub app: AppInfo,
    pub device: DeviceInfo,
    pub subject: RecordingSubject,
    pub placement: JournalPlacement,
    pub settings: SettingsSnapshot,
    pub thermal_at_start: Option<ThermalLevel>,
    pub power_at_start: Option<PowerAtStart>,
    pub performance_hint: Option<PerformanceHintMode>,
}

impl From<RecordingJournalStart> for JournalStartDetails {
    /// Видео: файл лежит в каталоге журналов, имя берётся от имени видеофайла (как всегда). Поле `mode` старта не
    /// читается: вид записи задан типом старта.
    fn from(start: RecordingJournalStart) -> Self {
        Self {
            app: start.app,
            device: start.device,
            placement: JournalPlacement::FlightRecorderDirectory {
                video_file_name: start.video.file_name.clone(),
            },
            subject: RecordingSubject::Video(start.video),
            settings: start.settings,
            thermal_at_start: start.thermal_at_start,
            power_at_start: start.power_at_start,
            performance_hint: start.performance_hint,
        }
    }
}

impl From<SceneJournalStart> for JournalStartDetails {
    /// Сцена: файл лежит в каталоге сцены под точным именем `<номер сцены>.journal.jsonl`.
    fn from(start: SceneJournalStart) -> Self {
        Self {
            app: start.app,
            device: start.device,
            placement: JournalPlacement::Directory {
                directory: start.scene_directory,
                file_stem: start.scene_id.as_str().to_owned(),
            },
            subject: RecordingSubject::Scene(start.scene_id),
            settings: start.settings,
            thermal_at_start: start.thermal_at_start,
            power_at_start: start.power_at_start,
            performance_hint: start.performance_hint,
        }
    }
}

/// Конец записи; несёт момент окончания (`footer.ended_ns`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingJournalEnd {
    moment: EndMoment,
}

/// Откуда берётся момент конца.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndMoment {
    /// «Сейчас» по часам службы, которая принимает конец: у значения своих часов нет, чтобы конец не разошёлся по
    /// шкале с метками записей.
    ServiceNow,
    /// Заданный момент шкалы BOOTTIME, нс.
    At(u64),
}

impl RecordingJournalEnd {
    /// Запись закончилась сейчас (по часам службы, в момент вызова `end_recording`).
    pub fn now() -> Self {
        Self {
            moment: EndMoment::ServiceNow,
        }
    }

    /// Запись закончилась в заданный момент шкалы BOOTTIME, нс.
    pub fn at(ended_ns: u64) -> Self {
        Self {
            moment: EndMoment::At(ended_ns),
        }
    }

    /// Момент конца, нс; `service_now_ns` читается, только если момент не задан явно.
    pub(crate) fn resolve(self, service_now_ns: impl FnOnce() -> u64) -> u64 {
        match self.moment {
            EndMoment::ServiceNow => service_now_ns(),
            EndMoment::At(ended_ns) => ended_ns,
        }
    }
}
