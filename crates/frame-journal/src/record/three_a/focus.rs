//! Записи слоя `focus` (сессия 05, FR38): состояние автофокуса и линзы кадра, план и исход фокусировки.
//!
//! Кто что пишет:
//! - поток камеры: `focus_frame` рядом с `camera_frame` на каждый кадр с результатом;
//! - движок камеры: `focus_state` при смене плана или прогресса и как повтор состояния (FR36).
//!
//! Сбой фокусировки сверх того пишется событием основы `focus_failed` (виден при любом наборе слоёв, FR4).

use serde::{Deserialize, Serialize};

use super::numbers::{self, number_option};
use super::vocab::{AfStateReading, FocusOutcomeKind, LensStateReading, StreamIntent};

/// `focus_frame`: что камера сообщила о фокусе в результате кадра.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FocusFrameRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Состояние автофокуса; нет — камера не сообщила.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub af_state: Option<AfStateReading>,
    /// Состояние линзы; нет — камера не сообщила.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lens_state: Option<LensStateReading>,
    /// Дистанция фокуса, диоптрии (0 — бесконечность); нет — камера не сообщила.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "number_option")]
    pub focus_distance_diopters: Option<f32>,
    /// Номер тапа, чей триггер фокуса породил этот результат (кадр разового запроса триггера).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_request: Option<u64>,
}

/// Почему записано `focus_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusStateCause {
    /// План или прогресс фокусировки изменились.
    Changed,
    /// Повтор состояния на первом событии нового файла журнала (FR36).
    JournalFileStart,
    /// Повтор состояния после включения слоя (FR36).
    LayerEnabled,
}

/// План фокуса движка (зеркало `FocusPlan`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum FocusPlanRecord {
    /// Объектив с неподвижным фокусом.
    FixedLens,
    /// Непрерывный автофокус.
    Continuous,
    /// Одна фокусировка по тапу.
    SingleShot {
        /// Номер тапа.
        request: u64,
    },
    /// Ручной фокус.
    Manual {
        /// Дистанция, диоптрии.
        #[serde(with = "numbers::number")]
        distance_diopters: f32,
    },
}

/// Прогресс фокусировки (зеркало `FocusProgress`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum FocusProgressRecord {
    /// Объектив с неподвижным фокусом.
    FixedLens,
    /// Ручной фокус.
    Manual,
    /// Непрерывный автофокус.
    Continuous {
        /// Последнее состояние автофокуса, если известно.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        af_state: Option<AfStateReading>,
    },
    /// Идёт фокусировка по тапу.
    Scanning {
        /// Номер тапа.
        request: u64,
    },
    /// Фокусировка по тапу закончена.
    Settled {
        /// Номер тапа.
        request: u64,
        /// Исход.
        outcome: FocusOutcomeKind,
    },
}

/// `focus_state`: план и прогресс фокуса движка. Пишется при смене и как повтор состояния (FR36).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FocusStateRecord {
    /// Почему запись.
    pub cause: FocusStateCause,
    /// План фокуса.
    pub plan: FocusPlanRecord,
    /// Для чего поток.
    pub capture_intent: StreamIntent,
    /// Прогресс.
    pub progress: FocusProgressRecord,
}

/// Запись слоя `focus`. Вид записи — внутренний тег `k`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum FocusRecord {
    FocusFrame(FocusFrameRecord),
    FocusState(FocusStateRecord),
}

impl FocusRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::FocusFrame(_) => "focus_frame",
            Self::FocusState(_) => "focus_state",
        }
    }
}
