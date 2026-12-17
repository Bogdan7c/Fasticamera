//! «Место» в файлах серии: в какой файл и в какую строку/смещение смотреть при ошибке.
//!
//! Каждая ошибка чтения и записи несёт [`FilePlace`], чтобы человек, получивший сообщение
//! «серия испорчена», сразу знал, где именно: `frames.jsonl, строка 12`.

use std::fmt;

use serde::Serialize;

/// Файл серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeriesFile {
    /// Каталог серии целиком (создание, список файлов).
    Directory,
    /// `series.json` — манифест.
    Manifest,
    /// `frames.bin` — байты кадров подряд.
    Frames,
    /// `frames.jsonl` — журнал событий кадров.
    FrameLog,
    /// `gyro.jsonl` — показания гироскопа.
    Gyro,
}

impl SeriesFile {
    /// Имя файла внутри каталога серии.
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Directory => ".",
            Self::Manifest => MANIFEST_FILE_NAME,
            Self::Frames => FRAMES_FILE_NAME,
            Self::FrameLog => FRAME_LOG_FILE_NAME,
            Self::Gyro => GYRO_FILE_NAME,
        }
    }
}

/// Имя манифеста серии.
pub const MANIFEST_FILE_NAME: &str = "series.json";
/// Имя временного манифеста: пишется целиком, затем переименовывается поверх настоящего.
pub const MANIFEST_TEMP_FILE_NAME: &str = "series.json.tmp";
/// Имя файла с байтами кадров.
pub const FRAMES_FILE_NAME: &str = "frames.bin";
/// Имя журнала событий кадров.
pub const FRAME_LOG_FILE_NAME: &str = "frames.jsonl";
/// Имя файла гироскопа.
pub const GYRO_FILE_NAME: &str = "gyro.jsonl";

/// Где внутри файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Location {
    /// Файл целиком (не открылся, не разобрался как единое целое).
    Whole,
    /// Строка текстового файла, нумерация с 1.
    Line(u64),
    /// Смещение в байтах от начала двоичного файла.
    Offset(u64),
}

/// Файл и место в нём.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilePlace {
    pub file: SeriesFile,
    pub location: Location,
}

impl FilePlace {
    pub const fn whole(file: SeriesFile) -> Self {
        Self {
            file,
            location: Location::Whole,
        }
    }

    pub const fn line(file: SeriesFile, line_number: u64) -> Self {
        Self {
            file,
            location: Location::Line(line_number),
        }
    }

    pub const fn offset(file: SeriesFile, byte_offset: u64) -> Self {
        Self {
            file,
            location: Location::Offset(byte_offset),
        }
    }
}

impl fmt::Display for FilePlace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_place(formatter, self.file.file_name(), self.location)
    }
}

/// Печатает «файл и место в нём» одинаково для серии и для сцены.
pub(crate) fn write_place(formatter: &mut fmt::Formatter<'_>, file_name: &str, location: Location) -> fmt::Result {
    match location {
        Location::Whole => write!(formatter, "{file_name}"),
        Location::Line(line_number) => write!(formatter, "{file_name}, строка {line_number}"),
        Location::Offset(byte_offset) => write!(formatter, "{file_name}, смещение {byte_offset}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_is_printed_with_file_and_position() {
        assert_eq!(
            FilePlace::line(SeriesFile::FrameLog, 12).to_string(),
            "frames.jsonl, строка 12"
        );
        assert_eq!(
            FilePlace::offset(SeriesFile::Frames, 4096).to_string(),
            "frames.bin, смещение 4096"
        );
        assert_eq!(FilePlace::whole(SeriesFile::Manifest).to_string(), "series.json");
    }
}
