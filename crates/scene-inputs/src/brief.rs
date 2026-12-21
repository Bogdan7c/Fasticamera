//! Короткие факты о сцене, нужные порту (E141): кто, какой формат, чья сборка, закрыта ли, где кончается разгон.
//!
//! Это НЕ копия `SceneFacts` читателя формата: в тех фактах лежат опись памяти алгоритмов, счётчики рекордера и связь
//! с журналом — то, что порту знать нельзя (память он набирает сам, FR50). Здесь только то, что описывает вход.

use camera_contract::capture_result::SensorTimestamp;
use raw_series::scene::{
    SceneCompletion, SceneFacts, SceneFrameRef, SceneStream, SceneWarmUp, WarmUpEnd, WarmUpRecord,
};

/// Закрыта ли сцена. От этого зависит, чем подтверждены файлы: печатью манифеста или только тем, что лежат на диске.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneClosure {
    /// Сцену закрыли: у каждого файла есть печать, читатель её сверяет.
    Closed,
    /// Запись оборвана (приложение убито, питание): печатей нет, файлы читаются как лежат.
    NotClosed,
    /// Серия версии 1: у неё свои исходы, сцены в смысле порта она не заменяет, но кадры читаются.
    LegacySeries,
}

/// Фаза сцены, в которой стоит кадр: разгон набирает память алгоритмов, полезная часть — то, что сравнивается.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePhase {
    /// Кадр раньше конца разгона: память порта набирается, сравнивать рано (FR85).
    WarmUp,
    /// Кадр на конце разгона или позже: полезная часть сцены.
    Useful,
    /// Где кончается разгон, неизвестно (сцена оборвана или это серия версии 1): кадру фазу назвать нельзя.
    NotSplit,
}

/// Где кончается разгон сцены (FR85).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmUpBoundary {
    /// Конец разгона неизвестен: у оборванной сцены он пишется только в итог, у серии версии 1 разгона не было.
    Unknown {
        /// Длительность, с которой шла запись, если она сохранилась.
        planned_nanos: Option<u64>,
    },
    /// Разгон кончился на этом кадре: с него идёт полезная часть. Метки сенсора общие для обеих камер.
    EndsAt {
        planned_nanos: u64,
        first_useful_frame: SceneFrameRef,
    },
    /// Сцена кончилась раньше разгона: в ней один разгон, полезной части нет.
    NeverEnds { planned_nanos: u64 },
}

impl WarmUpBoundary {
    fn of_scene(warm_up: &SceneWarmUp) -> Self {
        match warm_up {
            SceneWarmUp::NotRecorded => Self::Unknown { planned_nanos: None },
            SceneWarmUp::EndUnknown { duration_nanos } => Self::Unknown {
                planned_nanos: Some(*duration_nanos),
            },
            SceneWarmUp::Recorded(WarmUpRecord { duration_nanos, ends }) => match ends {
                WarmUpEnd::Reached { frame } => Self::EndsAt {
                    planned_nanos: *duration_nanos,
                    first_useful_frame: *frame,
                },
                WarmUpEnd::NotReached => Self::NeverEnds {
                    planned_nanos: *duration_nanos,
                },
            },
        }
    }

    /// Фаза кадра с такой меткой сенсора. Отметка конца разгона стоит на ПЕРВОМ кадре полезной части (так её ставит
    /// рекордер), поэтому кадр с этой же меткой уже полезный. Сравнение по метке, а не по номеру кадра: номера у
    /// камер свои, шкала времени общая.
    pub fn phase_of(&self, frame_time: SensorTimestamp) -> FramePhase {
        match self {
            Self::Unknown { .. } => FramePhase::NotSplit,
            Self::NeverEnds { .. } => FramePhase::WarmUp,
            Self::EndsAt { first_useful_frame, .. } => {
                if frame_time < first_useful_frame.sensor_timestamp {
                    FramePhase::WarmUp
                } else {
                    FramePhase::Useful
                }
            }
        }
    }
}

/// Факты о сцене для порта.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneBrief {
    pub scene_id: String,
    /// 1 — серия, 2 — сцена.
    pub format_version: u32,
    /// Ревизия исходников сборки, которая писала сцену; `None` — сборка её не сообщила.
    pub build_revision: Option<String>,
    pub closure: SceneClosure,
    /// Потоки кадров: сначала основной.
    pub streams: Vec<SceneStream>,
    /// Камеры, чьё описание лежит в сцене (у серии и оборванной сцены список пуст или собран по именам файлов).
    pub described_cameras: Vec<String>,
    pub warm_up: WarmUpBoundary,
}

impl SceneBrief {
    pub(crate) fn of_scene(facts: &SceneFacts, completion: &SceneCompletion, streams: Vec<SceneStream>) -> Self {
        Self {
            scene_id: facts.scene_id.clone(),
            format_version: facts.format_version,
            build_revision: facts.build_revision.clone(),
            closure: match completion {
                SceneCompletion::Ended { .. } => SceneClosure::Closed,
                SceneCompletion::AbandonedWithoutOutcome => SceneClosure::NotClosed,
                SceneCompletion::SeriesEnded(_) => SceneClosure::LegacySeries,
            },
            streams,
            described_cameras: facts
                .cameras
                .iter()
                .map(|camera| camera.camera.as_str().to_owned())
                .collect(),
            warm_up: WarmUpBoundary::of_scene(&facts.warm_up),
        }
    }
}
