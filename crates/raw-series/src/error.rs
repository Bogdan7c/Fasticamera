//! Ошибки записи и чтения серии. Каждая несёт место в файле (см. [`crate::place`]).

use std::io;
use std::path::PathBuf;

use shell_contract::clock::BoottimeNanos;

use crate::events::FrameIndex;
use crate::layout::LayoutError;
use crate::manifest::{ManifestIoError, ManifestReadError};
use crate::place::FilePlace;

/// Ошибка записи серии.
#[derive(Debug, thiserror::Error)]
pub enum SeriesWriteError {
    /// Накопитель заполнен. Отдельный вариант: вызывающий должен закончить серию исходом
    /// «нет места», а не считать это общей ошибкой ввода-вывода.
    #[error("нет места на накопителе при записи {place}")]
    OutOfSpace { place: FilePlace },
    #[error("ошибка записи {place}: {source}")]
    Io {
        place: FilePlace,
        #[source]
        source: io::Error,
    },
    #[error("каталог серии {directory} уже содержит серию")]
    AlreadyExists { directory: PathBuf },
    #[error("раскладка или области кадра неверны: {0}")]
    Layout(#[from] LayoutError),
    #[error("буфер кадра {actual_bytes} Б, а раскладка ждёт {expected_bytes} Б")]
    BufferLengthMismatch { expected_bytes: u64, actual_bytes: usize },
    #[error("ячейка кадра не подходит этой серии: {reason}")]
    StagedFrameRejected { reason: String },
    #[error("показание гироскопа {got:?} не позже предыдущего {previous:?}: метки обязаны расти")]
    GyroOutOfOrder {
        previous: BoottimeNanos,
        got: BoottimeNanos,
    },
    #[error("писатель остановлен после ошибки записи; серию можно только закрыть")]
    Poisoned,
    #[error("не удалось записать манифест: {0}")]
    Manifest(#[from] ManifestIoError),
    #[error("не удалось сериализовать строку {place}: {source}")]
    Serialize {
        place: FilePlace,
        #[source]
        source: serde_json::Error,
    },
}

impl SeriesWriteError {
    /// Превращает ошибку ввода-вывода в `OutOfSpace` (диск полон) или общий `Io`.
    pub(crate) fn from_io(place: FilePlace, source: io::Error) -> Self {
        if is_storage_full(&source) {
            Self::OutOfSpace { place }
        } else {
            Self::Io { place, source }
        }
    }

    /// Это нехватка места?
    pub fn is_out_of_space(&self) -> bool {
        match self {
            Self::OutOfSpace { .. } => true,
            Self::Manifest(ManifestIoError::Io { source, .. }) => is_storage_full(source),
            _ => false,
        }
    }
}

/// ENOSPC / EDQUOT: `ErrorKind::StorageFull` или `QuotaExceeded`.
fn is_storage_full(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
}

/// Ошибка чтения серии.
#[derive(Debug, thiserror::Error)]
pub enum SeriesReadError {
    #[error("не удалось прочитать {place}: {source}")]
    Io {
        place: FilePlace,
        #[source]
        source: io::Error,
    },
    /// Строка или файл разобраны неверно: испорчен или обрезан.
    #[error("{place}: повреждён или обрезан: {message}")]
    Malformed { place: FilePlace, message: String },
    #[error("{0}")]
    Manifest(#[from] ManifestReadError),
    #[error("серия «{series}»: {place}: {message}")]
    Inconsistent {
        series: String,
        place: FilePlace,
        message: String,
    },
    /// В `frames.bin` не хватает байт кадра (файл обрезан).
    #[error("кадр {frame:?}: {place}: нужно {needed_bytes} Б, в файле их меньше (файл обрезан)")]
    FramesTruncated {
        frame: FrameIndex,
        place: FilePlace,
        needed_bytes: u64,
    },
    #[error("кадр {frame:?}: контрольная сумма {actual:08x}, в журнале {expected:08x} (байты испорчены)")]
    CrcMismatch {
        frame: FrameIndex,
        expected: u32,
        actual: u32,
    },
    #[error("кадра {requested:?} нет: записано {written} кадров")]
    FrameOutOfRange { requested: FrameIndex, written: u64 },
}
