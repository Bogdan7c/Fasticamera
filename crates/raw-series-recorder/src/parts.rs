//! Входы рекордера сцены: из чего приложение собирает сцену и какие порты даёт.
//!
//! Приложение владеет решениями (какой каталог, какие датчики, какой конфиг сохранить), рекордер — ходом записи.

use std::path::PathBuf;
use std::sync::Arc;

use camera_contract::raw_metadata::CameraDescriptionSource;
use frame_journal::JournalSink;
use raw_frame_stream::LosslessFrames;
use raw_series::scene::{ConfigPart, SceneId, SceneStream};
use raw_series::{RecordingEnvironment, SeriesOrigin};
use shell_contract::thermal::ThermalSource;

use crate::config::SceneRecorderConfig;
use crate::ports::{ClockPort, FrameBytesPort, FramesStoragePort, FreeSpacePort, StreamLossPort};
use crate::sensor_feed::SensorFeed;

/// Поток кадров одной камеры сцены: очередь «ни одного молча» и порт чтения буфера.
pub struct StreamInput {
    pub stream: SceneStream,
    /// Потребитель, подключённый приложением ДО `begin_stream` с планом из [`SceneRecorderConfig::queue_plan`].
    pub frames: LosslessFrames,
    pub frame_bytes: Box<dyn FrameBytesPort>,
}

/// Часть настроек, сохранённая в сцену как есть (формат проверяет, что это JSON).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSnapshot {
    pub part: ConfigPart,
    pub json_text: String,
}

/// Всё, что нужно собрать сцену. Каталог сцены приложение уже создало (журнал начат внутри него).
pub struct SceneParts {
    pub scene_id: SceneId,
    /// Каталог сцены: в нём лежат манифест, кадры, датчики, звук и журнал.
    pub directory: PathBuf,
    pub origin: SeriesOrigin,
    pub environment: RecordingEnvironment,
    /// Ревизия исходников сборки; `None` — сборка её не сообщила.
    pub build_revision: Option<String>,
    pub config: SceneRecorderConfig,
    /// Основной поток обязателен, вторичный (вторая камера) — по желанию.
    pub streams: Vec<StreamInput>,
    /// Датчики сцены; описание гироскопа и гравитации даёт приложение.
    pub sensors: Vec<SensorFeed>,
    pub config_snapshots: Vec<ConfigSnapshot>,
    /// Журнал сцены: рекордер пишет в него четыре события сцены. Отключённый приёмник допустим.
    pub journal: JournalSink,
}

/// Порты платформы. Android-реализации живут в приложении, на ПК и в тестах — подставные.
#[derive(Clone)]
pub struct ScenePorts {
    pub free_space: Arc<dyn FreeSpacePort>,
    pub clock: Arc<dyn ClockPort>,
    pub frames_storage: Arc<dyn FramesStoragePort>,
    pub stream_loss: Arc<dyn StreamLossPort>,
    pub thermal: Arc<dyn ThermalSource>,
    pub camera_descriptions: Arc<dyn CameraDescriptionSource>,
}
