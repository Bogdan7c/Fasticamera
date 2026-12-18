//! Полный ответ камеры на кадр («капля», E97), прочитанный из `<сегмент>.results.bin`.
//!
//! Содержимое капли для формата непрозрачно: раскладку байт описывает `FORMAT.md`, хозяин раскладки —
//! `camera-contract`. Здесь капля только достаётся из файла и проверяется по сумме из индекса.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;

use super::error::SceneReadError;
use super::files::{ScenePlace, results_file_name};
use super::frame_line::RawResultRef;
use super::segment::{SceneStream, SegmentId};
use crate::events::FrameIndex;
use crate::frame_bytes_reader::{FrameBytesReadError, read_checked_bytes};
use crate::sealed_json::Checksum;

/// Файл ответов камеры сегмента, открытый на чтение.
#[derive(Debug, Clone)]
pub(super) enum ResultsFile {
    Open {
        name: Arc<str>,
        file: Arc<File>,
        /// Длина файла в момент открытия: капля, которая за неё выходит, не лежит в файле.
        bytes: u64,
    },
    /// Файла нет: у серии версии 1 их не бывает, у сцены он был, но пропал — тогда любой запрос к капле — ошибка.
    Absent { name: Arc<str> },
}

impl ResultsFile {
    /// Открывает файл сегмента. Пропавший файл открыть не мешает: кадры целы, а капли станут ошибкой.
    pub(super) fn open(directory: &Path, segment: SegmentId) -> Result<Self, SceneReadError> {
        let name = results_file_name(segment);
        match File::open(directory.join(&name)) {
            Ok(file) => {
                let bytes = file
                    .metadata()
                    .map_err(|source| SceneReadError::io(ScenePlace::whole(&name), source))?
                    .len();
                Ok(Self::Open {
                    name: Arc::from(name),
                    file: Arc::new(file),
                    bytes,
                })
            }
            Err(source) if source.kind() == ErrorKind::NotFound => Ok(Self::Absent { name: Arc::from(name) }),
            Err(source) => Err(SceneReadError::io(ScenePlace::whole(&name), source)),
        }
    }

    /// У серии версии 1 ответов камеры целиком нет.
    pub(super) fn none_for_series() -> Self {
        Self::Absent {
            name: Arc::from("results"),
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Open { name, .. } | Self::Absent { name } => name,
        }
    }
}

/// Полный ответ камеры на один кадр: где лежит и как проверить. Дёшево копируется и отдаётся другому потоку.
#[derive(Debug, Clone)]
pub struct RawResultBlob {
    file: ResultsFile,
    reference: RawResultRef,
    stream: SceneStream,
    frame: FrameIndex,
}

impl RawResultBlob {
    pub(super) fn new(file: &ResultsFile, reference: RawResultRef, stream: SceneStream, frame: FrameIndex) -> Self {
        Self {
            file: file.clone(),
            reference,
            stream,
            frame,
        }
    }

    /// Длина капли по индексу.
    pub fn length(&self) -> u64 {
        self.reference.length
    }

    /// Где капля лежит (для сообщений).
    pub fn place(&self) -> ScenePlace {
        ScenePlace::offset(self.file.name(), self.reference.offset)
    }

    /// Читает каплю целиком и сверяет сумму.
    pub fn read(&self) -> Result<Vec<u8>, SceneReadError> {
        let ResultsFile::Open { file, bytes, .. } = &self.file else {
            return Err(SceneReadError::FileAbsent {
                name: self.file.name().to_owned(),
            });
        };
        let outside = || SceneReadError::RawResultOutsideFile {
            place: self.place(),
            length: self.reference.length,
            file_bytes: *bytes,
        };
        // Длина — из индекса, а индекс могли испортить: выделять память под неё можно, только если капля
        // помещается в файл.
        let end = self
            .reference
            .offset
            .checked_add(self.reference.length)
            .ok_or_else(outside)?;
        if end > *bytes {
            return Err(outside());
        }
        let mut blob = vec![0u8; usize::try_from(self.reference.length).map_err(|_| outside())?];
        read_checked_bytes(file, self.reference.offset, self.reference.crc32c.0, &mut blob).map_err(
            |error| match error {
                FrameBytesReadError::Io(source) => SceneReadError::io(self.place(), source),
                FrameBytesReadError::Truncated => outside(),
                FrameBytesReadError::Damaged { actual } => SceneReadError::RawResultDamaged {
                    place: self.place(),
                    expected: self.reference.crc32c,
                    actual: Checksum(actual),
                },
            },
        )?;
        Ok(blob)
    }

    /// Поток и кадр, чья это капля.
    pub fn frame(&self) -> (SceneStream, FrameIndex) {
        (self.stream, self.frame)
    }
}
