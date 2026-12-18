//! Кадр, прочитанный из сцены: паспорт сразу, байты — по требованию.

use std::fs::File;
use std::sync::Arc;

use camera_contract::frame_passport::RawFramePassport;
use camera_contract::three_a::RequestOrigin;

use super::error::SceneReadError;
use super::files::ScenePlace;
use super::frame_line::{CameraLossBefore, SceneFrameLine};
use super::raw_result::RawResultBlob;
use super::segment::{SceneStream, SegmentId};
use crate::events::FrameIndex;
use crate::frame_bytes_reader::{FrameBytesReadError, read_checked_bytes, split_into_regions};
use crate::layout::FrameRegion;
use crate::reader::RecordedRegion;
use crate::sealed_json::Checksum;

/// Кадр сцены: кто он и где его байты.
#[derive(Debug, Clone)]
pub struct SceneFrame {
    pub stream: SceneStream,
    /// Номер кадра в потоке сцены.
    pub index: FrameIndex,
    pub segment: SegmentId,
    /// Паспорт «как видел бы ISP»: поток (общий `Arc` на весь непрерывный поток), номер кадра камеры, метка
    /// сенсора и полный ответ камеры.
    pub passport: RawFramePassport,
    pub camera_loss_before: CameraLossBefore,
    pub bytes: FrameBytes,
    /// Ответ камеры целиком, как отдала платформа; `None` — у кадра его нет.
    pub raw_result: Option<RawResultBlob>,
}

impl SceneFrame {
    /// Каким запросом снят кадр: поток, серия, вспышка, тап фокуса. `None` — ответа камеры у кадра нет, и
    /// происхождение неизвестно.
    pub fn origin(&self) -> Option<RequestOrigin> {
        self.passport
            .capture
            .details()
            .map(|details| details.result.three_a.origin)
    }
}

/// Файл кадров сегмента, открытый на чтение.
#[derive(Debug, Clone)]
pub(super) struct FramesFile {
    pub name: Arc<str>,
    pub file: Arc<File>,
    pub regions: Arc<[FrameRegion]>,
}

/// Место байтов кадра. Дёшево копируется и отдаётся другому потоку: читать можно из нескольких потоков
/// сразу, прямо в готовый буфер.
#[derive(Debug, Clone)]
pub struct FrameBytes {
    frames_file: FramesFile,
    stream: SceneStream,
    index: FrameIndex,
    offset: u64,
    length: u64,
    crc32c: Checksum,
}

impl FrameBytes {
    pub(super) fn new(frames_file: &FramesFile, stream: SceneStream, line: &SceneFrameLine) -> Self {
        Self {
            frames_file: frames_file.clone(),
            stream,
            index: line.index,
            offset: line.offset,
            length: line.length,
            crc32c: line.crc32c,
        }
    }

    /// Полезные байты кадра (все области подряд).
    pub fn length(&self) -> u64 {
        self.length
    }

    /// Области кадра в порядке байтов.
    pub fn regions(&self) -> &[FrameRegion] {
        &self.frames_file.regions
    }

    /// Где кадр лежит (для сообщений).
    pub fn place(&self) -> ScenePlace {
        ScenePlace::offset(&*self.frames_file.name, self.offset)
    }

    /// Читает кадр в начало `output` и сверяет сумму. Буфер может быть длиннее кадра, но не короче.
    pub fn read_into(&self, output: &mut [u8]) -> Result<(), SceneReadError> {
        let buffer_bytes = output.len();
        let frame_buffer = usize::try_from(self.length)
            .ok()
            .and_then(|length| output.get_mut(..length))
            .ok_or(SceneReadError::FrameBufferSize {
                frame_bytes: self.length,
                buffer_bytes,
            })?;
        read_checked_bytes(&self.frames_file.file, self.offset, self.crc32c.0, frame_buffer).map_err(
            |error| match error {
                FrameBytesReadError::Io(source) => SceneReadError::io(self.place(), source),
                FrameBytesReadError::Truncated => SceneReadError::FrameTruncated {
                    stream: self.stream,
                    frame: self.index,
                    place: self.place(),
                },
                FrameBytesReadError::Damaged { actual } => SceneReadError::FrameDamaged {
                    stream: self.stream,
                    frame: self.index,
                    place: self.place(),
                    expected: self.crc32c,
                    actual: Checksum(actual),
                },
            },
        )
    }

    /// Читает кадр и режет его на области.
    pub fn read_regions(&self) -> Result<Vec<RecordedRegion>, SceneReadError> {
        let length = usize::try_from(self.length).map_err(|_| SceneReadError::FrameBufferSize {
            frame_bytes: self.length,
            buffer_bytes: usize::MAX,
        })?;
        let mut bytes = vec![0u8; length];
        self.read_into(&mut bytes)?;
        Ok(split_into_regions(&self.frames_file.regions, &bytes))
    }
}
