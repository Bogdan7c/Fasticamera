//! Писатель эталонов: пиксели в общий файл, строка с суммой в индекс.

use std::io;
use std::path::Path;

use super::line::{ReferenceFrameEntry, ReferenceLine, ReferenceSkipReason};
use super::{REFERENCE_BYTES_FILE_NAME, REFERENCE_INDEX_FILE_NAME, ReferenceFrameInfo, ReferenceKey};
use crate::crc32c::crc32c;
use crate::scene::line_file::LineFileWriter;
use crate::scene::{FileSeal, SceneWriteError};
use crate::sealed_json::Checksum;

/// Чем кончилась передача кадра писателю.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceWrite {
    Written,
    /// Не записан из-за предела объёма; строка пропуска в индексе уже стоит.
    Skipped(ReferenceSkipReason),
}

/// Писатель эталонов одного каталога. Из сцены его открывает
/// [`SceneWriter::open_reference_track`](crate::scene::SceneWriter::open_reference_track) и забирает обратно для
/// печати; в папке прогона он живёт сам по себе.
#[derive(Debug)]
pub struct ReferenceWriter {
    pixels: LineFileWriter,
    index: LineFileWriter,
    room: ReferenceRoom,
    /// Сколько байт пикселей уже записано.
    written_bytes: u64,
}

/// Сколько места могут занять эталоны. Предел самой сцены (кадры сенсора) они не уменьшают.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceRoom {
    /// Предел самих эталонов.
    pub own_limit_bytes: u64,
    /// Свободное место накопителя сверх всей сцены и запаса: больше этого эталоны отняли бы у кадров сенсора.
    pub spare_bytes: u64,
}

impl ReferenceWriter {
    /// Отдельный каталог вне сцены (папка прогона на ПК). Существующие файлы — ошибка, а не перезапись.
    pub fn create(directory: &Path, limit_bytes: u64) -> Result<Self, SceneWriteError> {
        Self::in_room(
            directory,
            ReferenceRoom {
                own_limit_bytes: limit_bytes,
                spare_bytes: u64::MAX,
            },
        )
    }

    pub(crate) fn in_room(directory: &Path, room: ReferenceRoom) -> Result<Self, SceneWriteError> {
        Ok(Self {
            pixels: LineFileWriter::create(directory, REFERENCE_BYTES_FILE_NAME)?,
            index: LineFileWriter::create(directory, REFERENCE_INDEX_FILE_NAME)?,
            room,
            written_bytes: 0,
        })
    }

    /// Дописывает кадр. `pixels` — ровно `info.byte_length()` байт.
    ///
    /// Ошибка накопителя не оставляет обрывка: писать дальше можно, решает вызывающий.
    pub fn write_frame(&mut self, info: ReferenceFrameInfo, pixels: &[u8]) -> Result<ReferenceWrite, SceneWriteError> {
        let expected_bytes = info.byte_length();
        if pixels.len() as u64 != expected_bytes {
            return Err(SceneWriteError::BufferLengthMismatch {
                expected_bytes,
                actual_bytes: pixels.len(),
            });
        }
        let after = self.written_bytes.saturating_add(expected_bytes);
        let refusal = if after > self.room.own_limit_bytes {
            Some(ReferenceSkipReason::ByteLimit)
        } else {
            (after > self.room.spare_bytes).then_some(ReferenceSkipReason::SceneLimit)
        };
        if let Some(reason) = refusal {
            self.record_skip(info.key, reason)?;
            return Ok(ReferenceWrite::Skipped(reason));
        }
        // Пиксели раньше строки индекса: строка не должна называть то, чего в файле ещё нет.
        let offset = self.pixels.append_bytes(pixels)?;
        self.written_bytes = after;
        let entry = ReferenceFrameEntry {
            info,
            offset,
            bytes: expected_bytes,
            crc32c: Checksum(crc32c(pixels)),
        };
        self.index.append(&[entry.line()])?;
        Ok(ReferenceWrite::Written)
    }

    /// Очередной эталон не записан: строка с ключом кадра и причиной.
    pub fn record_skip(&mut self, key: ReferenceKey, reason: ReferenceSkipReason) -> Result<(), SceneWriteError> {
        self.index.append(&[ReferenceLine::Skipped {
            sequence: key.sequence,
            sensor_ns: key.sensor_ns,
            reason,
        }])
    }

    /// Сбрасывает оба файла на носитель.
    pub fn sync(&mut self) -> io::Result<()> {
        let pixels = self.pixels.sync();
        pixels.and(self.index.sync())
    }

    /// Печать индекса для манифеста сцены.
    pub(crate) fn index_seal(&self) -> FileSeal {
        self.index.file_seal()
    }
}
