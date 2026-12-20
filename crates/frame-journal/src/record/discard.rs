//! Судьба кадра, который камера отдала, а видеопуть выбросил сознательно (событие `frame_discarded`, sim-04d).
//!
//! Это НЕ потеря скорости (`frame_lost`): система успевала, но кадр стал не нужен — сменилась камера, закрылся путь,
//! кадр опоздал. Раньше такие кадры исчезали между `camera_frame` и `video_step` без единой строки. Отдельный вид
//! события, а не новое слово в `frame_lost.reason`, выбран намеренно: новое слово закрытого словаря растит версию
//! схемы, разбор потерь искал бы виновника «по часам» там, где его нет, а сверка сцены приняла бы выброс за
//! объяснение настоящей потери рекордера.

use serde::{Deserialize, Serialize};

use super::EventRecord;

/// Где лежал кадр, когда его выбросили (`frame_discarded.place`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameDiscardPlace {
    /// Окно «взгляда вперёд» стабилизатора: кадр принят, но ещё не выдан на шаг видео.
    StabilizerLookAhead,
    /// Очередь видоискателя в потоке кадров: рендер кадр ещё не забрал.
    ViewfinderQueue,
    /// Приём видеопути: кадр забран из очереди, но дальше не пошёл.
    VideoIntake,
}

/// Почему кадр выброшен (`frame_discarded.cause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameDiscardCause {
    /// Поток камеры кончился: переворот, тап по объективу с холодной камерой, пересборка сессии.
    StreamEnded,
    /// Показываемая камера обменялась ролями с прогретой, поток не останавливался.
    StreamExchanged,
    /// Направление камеры сменилось без остановки потока: план стабилизатора начат заново.
    FacingChanged,
    /// Видеопуть снят с взвода или закрыт.
    PathClosed,
    /// Кадр опубликован позже, чем рендер забрал более новый.
    PublishedLate,
    /// Метка сенсора не новее уже принятого кадра (первый кадр новой камеры раньше последнего кадра старой).
    TimestampNotNewer,
}

impl EventRecord {
    /// Кадр `seq` с меткой `sensor_ns` выброшен без шага видео: где он лежал и почему.
    pub fn frame_discarded(seq: u64, sensor_ns: i64, place: FrameDiscardPlace, cause: FrameDiscardCause) -> Self {
        Self::FrameDiscarded {
            seq,
            sensor_ns,
            place,
            cause,
        }
    }
}
