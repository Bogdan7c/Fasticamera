//! События кадров (`frames.jsonl`): по строке на событие, дописываются по ходу серии.
//!
//! Строка — самодостаточный JSON с полем `event`. Пример записанного кадра:
//! `{"event":"written","index":0,"sequence":12,"sensor_timestamp":1000000,"offset":0,"length":15728640,"crc32c":2315,"capture":{"state":"missing","reason":"pairing_timed_out"}}`

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence};
use serde::{Deserialize, Serialize};

use crate::manifest::{InterruptionCause, SkipReason};

/// Порядковый номер записанного кадра в серии (0, 1, 2…) — позиция среди `written`-событий.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FrameIndex(pub u64);

/// Записанный кадр.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WrittenFrame {
    pub index: FrameIndex,
    /// Сквозной номер кадра потока (по нему видны пропуски).
    pub sequence: FrameSequence,
    pub sensor_timestamp: SensorTimestamp,
    /// Смещение кадра в `frames.bin`.
    pub offset: u64,
    /// Длина кадра в `frames.bin` (равна `frame_bytes` манифеста).
    pub length: u64,
    /// CRC32C записанных байт кадра.
    pub crc32c: u32,
    /// Покадровые метаданные: пара кадра или честное «нет пары» с причиной.
    pub capture: FrameCaptureMeta,
}

/// Пропущенный кадр: потеря названа с причиной.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedFrame {
    /// Номер кадра потока, если он известен (при сбое чтения буфера известен, при потере в
    /// очереди — тоже; `None` — кадр даже не успели опознать).
    pub sequence: Option<FrameSequence>,
    pub sensor_timestamp: Option<SensorTimestamp>,
    pub reason: SkipReason,
}

/// Прерывание потока камерой.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interruption {
    pub cause: InterruptionCause,
    /// Сколько кадров, уже принятых потоком, выброшено при прерывании.
    pub discarded: u64,
}

/// Строка `frames.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "событие живёт одну строку журнала (разобрали — переложили в список), Box на каждый из 60 кадров в секунду \
              ничего не даёт; размер — это копия паспорта кадра с метаданными"
)]
#[serde(rename_all = "snake_case", tag = "event")]
pub enum FrameEvent {
    Written(WrittenFrame),
    Skipped(SkippedFrame),
    Interrupted(Interruption),
}
