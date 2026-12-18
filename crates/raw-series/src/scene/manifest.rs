//! Манифест сцены: `series.json` версии 2.
//!
//! Маркер формата и имя файла те же, что у серии: это один формат, версия отличает сцену от серии. Прежний
//! читатель серий честно отвечает на сцену «версия 2 не поддерживается».
//!
//! Манифест пишется дважды, оба раза атомарно: в начале с исходом `in_progress` и при закрытии — с итогом.
//! Сцену без итога (приложение убито, питание) читают по заголовкам сегментов и индексам.

use serde::{Deserialize, Serialize};

use super::audio_line::AudioTrackSummary;
use super::camera_description::CameraDescriptionFile;
use super::config_part::ConfigPart;
use super::memory::SceneMemory;
use super::segment::{SceneStream, SegmentFacts};
use super::sensor::SensorDescriptor;
use super::sensor_line::SensorTrackSummary;
use super::warm_up::WarmUpRecord;
use crate::manifest::{
    EnvironmentFacts, InterruptionCause, RecordingEnvironment, SeriesOrigin, SeriesStamp, SkipReason,
};
use crate::sealed_json::Checksum;
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;

/// Версия формата сцены. Увеличивается при несовместимом изменении любого файла сцены.
pub const SCENE_FORMAT_VERSION: u32 = 2;

/// Общий номер сцены: имя каталога, он же — в заголовке журнала (связь двух записей).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct SceneId(String);

/// Номер сцены не годится как имя каталога.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("номер сцены «{0}»: начинается с латинской буквы или цифры, дальше ещё «.», «_» и «-»")]
pub struct InvalidSceneId(String);

impl SceneId {
    /// Правило то же, что у сценария переноса (`raw_series_pull.py`): имя безопасно в командной строке.
    pub fn new(id: impl Into<String>) -> Result<Self, InvalidSceneId> {
        let id = id.into();
        let is_safe = id.bytes().next().is_some_and(|first| first.is_ascii_alphanumeric())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if is_safe { Ok(Self(id)) } else { Err(InvalidSceneId(id)) }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SceneId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl std::fmt::Display for SceneId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Пределы записи. Значения — из конфига рекордера: формат их не выбирает, а хранит и соблюдает.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneLimits {
    /// Предел объёма сцены: сумма файлов кадров всех потоков (FR68).
    pub scene_bytes: u64,
    /// Предел одного файла кадров. От него же зависит память читателя: он держит индекс одного сегмента.
    pub segment_bytes: u64,
}

/// Почему сцена кончилась.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SceneEnding {
    /// Остановил человек или сценарий.
    Stopped,
    /// Следующий кадр не поместился бы в предел объёма ([`SceneLimits::scene_bytes`]).
    SizeLimit,
    /// Кончилось место на накопителе.
    OutOfSpace,
    /// Рекордер потерял кадр, который телефон обработал (FR69). Последним в сцене стоит последний целый
    /// кадр перед потерей, а здесь — какой потерян и почему.
    RecorderLost {
        stream: SceneStream,
        /// `None` — кадр не успели опознать.
        sequence: Option<FrameSequence>,
        sensor_timestamp: Option<SensorTimestamp>,
        reason: SkipReason,
    },
    /// Накопитель отказал при записи.
    WriteFailed { message: String },
    /// Камера перестала отдавать кадры (забрало другое приложение, отключилась) и не вернулась.
    CameraInterrupted { cause: InterruptionCause },
    /// Приложение ушло в фон, и запись пришлось остановить. Остановка не человеком и не сценарием, и камера
    /// здесь ни при чём: ушло приложение, а не камера.
    AppBackgrounded,
}

/// Исход сцены. Форма `{"state": …}` — та же, что у серии: по ней сценарий переноса узнаёт незакрытую.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum SceneOutcome {
    /// Пишется или оборвана: итога нет.
    InProgress,
    Ended {
        ending: SceneEnding,
    },
}

/// Дошли ли данные до носителя при закрытии.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum DataSync {
    /// Сцена ещё не закрыта.
    NotFinished,
    Synced,
    /// Сброс не удался: сбой питания сразу после закрытия мог бы отнять хвост. Верить можно суммам.
    Failed {
        message: String,
    },
}

/// Файл и его печать: длина и сумма всех байт.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSeal {
    pub name: String,
    pub bytes: u64,
    pub crc32c: Checksum,
}

/// Связь с журналом. `raw-series` не знает, что в журнале: только имя файла и сумма.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum JournalLink {
    /// Журнал закрыт и лежит в каталоге сцены.
    Linked { file: FileSeal },
    /// Журнала при сцене нет; почему — словами того, кто закрывал сцену.
    Missing { reason: String },
}

/// Часть конфигурации, сохранённая в сцене (печать файла — в [`SceneManifest::files`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFile {
    pub part: ConfigPart,
    pub file_name: String,
}

/// Счётчики сцены.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneCounters {
    /// Записано кадров во всех потоках.
    pub written: u64,
    /// Потеряно камерой внутри сцены (сумма по сегментам).
    pub camera_lost_frames: u64,
    /// Занято файлами кадров.
    pub frames_file_bytes: u64,
    /// Сколько раз приёмник кадров камеры упёрся в предел пула: кадры не потеряны, а задержаны.
    pub reader_pool_exhaustions: u64,
}

/// Счётчики сцены у читателя: «записаны итогом» отдельно от «итога нет» (нули оборванной сцены — не результат).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosingCounters {
    /// Сцену закрыли итогом: счётчики посчитаны за всю сцену.
    Recorded(SceneCounters),
    /// Итога нет (оборванная сцена) или это серия версии 1: счётчиков сцены нет, нули выдумывать нельзя.
    NotRecorded,
}

impl ClosingCounters {
    /// Счётчики, если сцену закрыли итогом; `None` — итога нет (не путать с нулями).
    pub fn recorded(self) -> Option<SceneCounters> {
        match self {
            Self::Recorded(counters) => Some(counters),
            Self::NotRecorded => None,
        }
    }
}

/// Датчик в манифесте: файл, описание из платформы и итог по показаниям.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorTrackRecord {
    /// Файл показаний в каталоге сцены.
    pub file: String,
    pub description: SensorDescriptor,
    pub summary: SensorTrackSummary,
}

/// Манифест сцены.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneManifest {
    /// Всегда [`crate::FORMAT_MARKER`].
    pub format: String,
    /// Всегда [`SCENE_FORMAT_VERSION`].
    pub version: u32,
    pub scene_id: SceneId,
    pub origin: SeriesOrigin,
    pub environment: RecordingEnvironment,
    /// Ревизия исходников сборки; `None` — сборка её не сообщила.
    pub build_revision: Option<String>,
    pub started: SeriesStamp,
    pub start_facts: EnvironmentFacts,
    pub limits: SceneLimits,
    /// Разгон в начале сцены (FR85).
    pub warm_up: WarmUpRecord,
    /// Опись памяти алгоритмов на старте сцены (E99).
    pub memory: SceneMemory,
    pub outcome: SceneOutcome,
    /// Факты в конце; `None`, пока сцена не закрыта.
    pub end_facts: Option<EnvironmentFacts>,
    pub data_sync: DataSync,
    pub counters: SceneCounters,
    /// Сегменты всех потоков: сначала основной, внутри потока — по порядку.
    pub segments: Vec<SegmentFacts>,
    /// Датчики в том порядке, в котором их открывали; гироскоп и гравитация среди них.
    pub sensors: Vec<SensorTrackRecord>,
    pub audio: AudioTrackSummary,
    /// Описания камер целиком, по одному на камеру.
    pub cameras: Vec<CameraDescriptionFile>,
    pub config: Vec<ConfigFile>,
    pub journal: JournalLink,
    /// Печати всех файлов, кроме манифеста (у него своя внутри), файлов кадров и звука: у тех суммы стоят
    /// на каждом кадре и блоке.
    pub files: Vec<FileSeal>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_id_is_safe_as_a_directory_name_and_in_a_shell() {
        for bad in ["", ".hidden", "-rf", "a/b", "a b", "сцена", "a;b", "../x"] {
            assert!(SceneId::new(bad).is_err(), "«{bad}» принято");
            assert!(
                serde_json::from_value::<SceneId>(serde_json::json!(bad)).is_err(),
                "«{bad}» прочитано"
            );
        }
        assert!(SceneId::new("20261217-181500_cam2").is_ok());
    }
}
