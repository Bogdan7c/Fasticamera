//! Строки индекса эталонов.

use serde::{Deserialize, Serialize};

use super::{ReferenceFrameInfo, ReferenceGamut, ReferenceKey, ReferencePixelFormat, ReferenceTransfer};
use crate::sealed_json::Checksum;

/// Почему очередной эталон не записан.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceSkipReason {
    /// Все приёмные буферы видеокарты были заняты.
    BuffersBusy,
    /// Писатель сцены отставал от камеры: накопитель отдан кадрам сенсора.
    WriterBusy,
    /// Исчерпан предел объёма эталонов.
    ByteLimit,
    /// На накопителе не осталось места сверх объёма самой сцены.
    SceneLimit,
    /// Копия с видеокарты не получена.
    CopyFailed,
    /// Кадр не записался на накопитель.
    WriteFailed,
    /// Сцена кончилась, пока копия кадра ещё летела на видеокарте.
    SceneEnded,
    /// Срок настал, а картинки видеоцепочки с кадром нет.
    NoPicture,
}

/// Строка файла индекса.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum ReferenceLine {
    Frame {
        sequence: u64,
        sensor_ns: i64,
        /// Смещение кадра в файле пикселей.
        offset: u64,
        bytes: u64,
        width: u32,
        height: u32,
        format: ReferencePixelFormat,
        row_stride_bytes: u64,
        gamut: ReferenceGamut,
        transfer: ReferenceTransfer,
        crc32c: Checksum,
    },
    Skipped {
        sequence: u64,
        sensor_ns: i64,
        reason: ReferenceSkipReason,
    },
}

/// Записанный кадр-эталон.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceFrameEntry {
    pub info: ReferenceFrameInfo,
    /// Смещение в файле пикселей.
    pub offset: u64,
    pub bytes: u64,
    pub crc32c: Checksum,
}

impl ReferenceFrameEntry {
    pub(super) fn line(&self) -> ReferenceLine {
        let info = self.info;
        ReferenceLine::Frame {
            sequence: info.key.sequence,
            sensor_ns: info.key.sensor_ns,
            offset: self.offset,
            bytes: self.bytes,
            width: info.width,
            height: info.height,
            format: info.format,
            row_stride_bytes: info.row_stride_bytes(),
            gamut: info.gamut,
            transfer: info.transfer,
            crc32c: self.crc32c,
        }
    }
}

/// Пропущенный эталон.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceSkipEntry {
    pub key: ReferenceKey,
    pub reason: ReferenceSkipReason,
}
