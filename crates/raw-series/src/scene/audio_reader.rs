//! Чтение звука сцены: индекс — проходом, байты — по блокам.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;

use super::audio_line::{AudioBlock, AudioLine};
use super::error::SceneReadError;
use super::files::{AUDIO_BYTES_FILE_NAME, AUDIO_INDEX_FILE_NAME, ScenePlace};
use super::line_file::{LineCursor, LineFile, OptionalFile};
use crate::frame_bytes_reader::{FrameBytesReadError, read_checked_bytes};

/// Звуковая дорожка сцены.
#[derive(Debug, Clone)]
pub struct SceneAudio {
    /// `None` — индекс пропал.
    index: Option<LineFile>,
    /// `None` — файл с байтами пропал.
    bytes: Option<Arc<File>>,
}

impl SceneAudio {
    /// Открывает дорожку. `None` — её не успели завести. Пропавший файл открыть не мешает: кадры сцены целы, а
    /// запрос к нему вернёт ошибку.
    pub(super) fn open(directory: &Path, index: OptionalFile) -> Result<Option<Self>, SceneReadError> {
        let index = match index {
            OptionalFile::Present(index) => Some(index),
            OptionalFile::Missing => None,
            OptionalFile::NotCreated => return Ok(None),
        };
        let bytes = match File::open(directory.join(AUDIO_BYTES_FILE_NAME)) {
            Ok(bytes) => Some(Arc::new(bytes)),
            Err(source) if source.kind() == ErrorKind::NotFound => None,
            Err(source) => return Err(SceneReadError::io(ScenePlace::whole(AUDIO_BYTES_FILE_NAME), source)),
        };
        Ok(Some(Self { index, bytes }))
    }

    /// Пропал ли файл с байтами звука.
    pub(super) fn has_lost_its_bytes(&self) -> bool {
        self.bytes.is_none()
    }

    /// Строки индекса по порядку: формат, блоки, дыры. У пропавшего индекса единственная «строка» — ошибка.
    pub fn lines(&self) -> AudioLines {
        AudioLines {
            cursor: self.index.as_ref().map(LineFile::lines),
            index_is_missing: self.index.is_none(),
        }
    }

    /// Байты блока в формате, объявленном последней строкой `opened` перед ним.
    pub fn read_block(&self, block: &AudioBlock) -> Result<Vec<u8>, SceneReadError> {
        let place = ScenePlace::offset(AUDIO_BYTES_FILE_NAME, block.offset);
        let damaged = |message: String| SceneReadError::Damaged {
            place: place.clone(),
            message,
        };
        // Длина — из файла: испорченный индекс не должен заставить выделить гигабайты.
        let bytes_file = self.bytes.as_deref().ok_or_else(|| SceneReadError::FileAbsent {
            name: AUDIO_BYTES_FILE_NAME.to_owned(),
        })?;
        let file_bytes = bytes_file
            .metadata()
            .map_err(|source| SceneReadError::io(place.clone(), source))?
            .len();
        let fits = block
            .offset
            .checked_add(block.length)
            .is_some_and(|end| end <= file_bytes);
        let length = usize::try_from(block.length).ok().filter(|_| fits);
        let mut bytes = vec![
            0u8;
            length
                .ok_or_else(|| damaged(format!("файл {AUDIO_INDEX_FILE_NAME} обещает больше звука")))?
        ];
        read_checked_bytes(bytes_file, block.offset, block.crc32c.0, &mut bytes).map_err(|error| match error {
            FrameBytesReadError::Io(source) => SceneReadError::io(place.clone(), source),
            FrameBytesReadError::Truncated => damaged("файл кончился раньше блока".to_owned()),
            FrameBytesReadError::Damaged { .. } => damaged(format!("сумма блока звука не {}", block.crc32c)),
        })?;
        Ok(bytes)
    }
}

/// Проход по индексу звука.
#[derive(Debug)]
pub struct AudioLines {
    cursor: Option<LineCursor>,
    /// О пропавшем индексе надо сказать один раз.
    index_is_missing: bool,
}

impl Iterator for AudioLines {
    type Item = Result<AudioLine, SceneReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        if std::mem::take(&mut self.index_is_missing) {
            return Some(Err(SceneReadError::FileAbsent {
                name: AUDIO_INDEX_FILE_NAME.to_owned(),
            }));
        }
        let line = self.cursor.as_mut()?.next()?;
        Some(line.and_then(|line| line.unseal()))
    }
}
