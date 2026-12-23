//! Отдельный вход сверки: эталоны сцены или прогона. Читателю сцены и входам порта он не нужен.

use std::fs::File;
use std::path::{Path, PathBuf};

use super::line::{ReferenceFrameEntry, ReferenceLine, ReferenceSkipEntry};
use super::{REFERENCE_BYTES_FILE_NAME, REFERENCE_INDEX_FILE_NAME, ReferenceFrameInfo, ReferenceKey};
use crate::crc32c::crc32c;
use crate::frame_bytes_reader::read_exact_from;
use crate::scene::line_file::LineFile;
use crate::scene::{ScenePlace, SceneReadError};
use crate::sealed_json::Checksum;

/// Эталоны одного каталога (сцены или прогона).
#[derive(Debug)]
pub struct ReferenceReader {
    directory: PathBuf,
    frames: Vec<ReferenceFrameEntry>,
    skipped: Vec<ReferenceSkipEntry>,
}

impl ReferenceReader {
    /// Читает индекс. `None` — эталонов в каталоге нет (тумблер был выключен, сцена старая). Оборванная последняя
    /// строка (запись прервали) отбрасывается; испорченная строка — ошибка с её местом.
    pub fn open(directory: &Path) -> Result<Option<Self>, SceneReadError> {
        let mut index = match LineFile::open(directory, REFERENCE_INDEX_FILE_NAME) {
            Ok(index) => index,
            Err(error) if error.is_file_not_found() => return Ok(None),
            Err(error) => return Err(error),
        };
        index.drop_unfinished_line()?;
        let mut reader = Self {
            directory: directory.to_owned(),
            frames: Vec::new(),
            skipped: Vec::new(),
        };
        for line in index.lines() {
            let line = line?;
            reader.take_line(line.unseal()?, &line.place)?;
        }
        Ok(Some(reader))
    }

    fn take_line(&mut self, line: ReferenceLine, place: &ScenePlace) -> Result<(), SceneReadError> {
        match line {
            ReferenceLine::Frame {
                sequence,
                sensor_ns,
                offset,
                bytes,
                width,
                height,
                format,
                row_stride_bytes,
                gamut,
                transfer,
                crc32c,
            } => {
                let info = ReferenceFrameInfo {
                    key: ReferenceKey { sequence, sensor_ns },
                    width,
                    height,
                    format,
                    gamut,
                    transfer,
                };
                if info.row_stride_bytes() != row_stride_bytes || info.byte_length() != bytes {
                    return Err(SceneReadError::Inconsistent {
                        place: place.clone(),
                        message: format!("{bytes} Б при шаге {row_stride_bytes} не сходятся с кадром {width}x{height}"),
                    });
                }
                self.frames.push(ReferenceFrameEntry {
                    info,
                    offset,
                    bytes,
                    crc32c,
                });
            }
            ReferenceLine::Skipped {
                sequence,
                sensor_ns,
                reason,
            } => self.skipped.push(ReferenceSkipEntry {
                key: ReferenceKey { sequence, sensor_ns },
                reason,
            }),
        }
        Ok(())
    }

    /// Записанные кадры в порядке записи.
    pub fn frames(&self) -> &[ReferenceFrameEntry] {
        &self.frames
    }

    /// Пропущенные эталоны.
    pub fn skipped(&self) -> &[ReferenceSkipEntry] {
        &self.skipped
    }

    /// Пиксели кадра с проверкой суммы.
    pub fn read_pixels(&self, entry: &ReferenceFrameEntry) -> Result<Vec<u8>, SceneReadError> {
        let place = || ScenePlace::offset(REFERENCE_BYTES_FILE_NAME, entry.offset);
        let to_io = |source| SceneReadError::io(place(), source);
        let file = File::open(self.directory.join(REFERENCE_BYTES_FILE_NAME)).map_err(to_io)?;
        let file_bytes = file.metadata().map_err(to_io)?.len();
        // Длину берём из индекса только после проверки по файлу: чужое число не должно выделять память.
        let end = entry.offset.checked_add(entry.bytes);
        let fits_file = end.is_some_and(|end| end <= file_bytes);
        let length = usize::try_from(entry.bytes).ok().filter(|_| fits_file);
        let Some(length) = length else {
            return Err(SceneReadError::Damaged {
                place: place(),
                message: format!("файл кончился раньше кадра: {file_bytes} Б"),
            });
        };
        let mut pixels = vec![0u8; length];
        read_exact_from(&file, entry.offset, &mut pixels).map_err(to_io)?;
        let actual = Checksum(crc32c(&pixels));
        if actual != entry.crc32c {
            return Err(SceneReadError::Damaged {
                place: place(),
                message: format!("контрольная сумма {actual}, в индексе {}", entry.crc32c),
            });
        }
        Ok(pixels)
    }
}
