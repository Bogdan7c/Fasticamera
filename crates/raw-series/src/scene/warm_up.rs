//! Разгон сцены (FR85): первые секунды, за которые память алгоритмов набирается заново и на телефоне, и в порте.
//!
//! Кадры разгона лежат в сцене, как и все остальные: порт набирает память только из кадров, которые видит.
//! Формат хранит длительность, с которой шла запись, и кадр, на котором разгон кончился.

use serde::{Deserialize, Serialize};

use super::memory::SceneFrameRef;

/// Каким разгон был задуман: длительность из конфига рекордера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarmUpPlan {
    pub duration_nanos: u64,
}

/// Кончился ли разгон до конца сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum WarmUpEnd {
    /// Разгон кончился на этом кадре: с него идёт полезная часть.
    Reached { frame: SceneFrameRef },
    /// Сцена кончилась раньше: в ней один разгон.
    NotReached,
}

/// Разгон в манифесте сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarmUpRecord {
    pub duration_nanos: u64,
    pub ends: WarmUpEnd,
}

/// Что читатель знает о разгоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneWarmUp {
    /// Серия версии 1: разгона в ней не было.
    NotRecorded,
    /// Сцена без итога: длительность известна, а кончился ли разгон — нет (конец пишется в итоговый манифест).
    EndUnknown {
        duration_nanos: u64,
    },
    Recorded(WarmUpRecord),
}

impl SceneWarmUp {
    /// Есть ли в сцене полезная часть — кадры после разгона. Нет только у закрытой сцены, в которой разгон не
    /// кончился: её можно проверить и забрать, но проигрывать нечего. У серии версии 1 разгона не было, а у сцены
    /// без итога его конец неизвестен: кадры не отнимаем.
    pub fn has_useful_part(&self) -> bool {
        !matches!(
            self,
            Self::Recorded(WarmUpRecord {
                ends: WarmUpEnd::NotReached,
                ..
            })
        )
    }

    /// Кадр, на котором разгон кончился; `None` — не кончился или неизвестно.
    pub fn end_frame(&self) -> Option<SceneFrameRef> {
        match self {
            Self::Recorded(WarmUpRecord {
                ends: WarmUpEnd::Reached { frame },
                ..
            }) => Some(*frame),
            _ => None,
        }
    }
}
