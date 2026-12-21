//! Имена файлов сцены и «место» в них.
//!
//! Каталог сцены плоский: все файлы лежат рядом, без вложенных папок. Так его одним списком забирает
//! сценарий переноса, а одного `fsync` каталога хватает, чтобы после сбоя питания не пропал ни один файл.

use std::fmt;

use serde::Serialize;

use super::camera_description::CameraName;
use super::config_part::ConfigPart;
use super::segment::SegmentId;
use crate::place::{Location, write_place};

/// Показания гироскопа.
pub const GYRO_FILE_NAME: &str = "gyro.jsonl";
/// Показания датчика гравитации.
pub const GRAVITY_FILE_NAME: &str = "gravity.jsonl";
/// Показания акселерометра.
pub const ACCEL_FILE_NAME: &str = "accel.jsonl";
/// Необработанный гироскоп: показания и оценка смещения нуля.
pub const GYRO_UNCAL_FILE_NAME: &str = "gyro-uncal.jsonl";
/// Необработанный акселерометр: показания и оценка смещения нуля.
pub const ACCEL_UNCAL_FILE_NAME: &str = "accel-uncal.jsonl";
/// Индекс звука: формат, блоки, дыры.
pub const AUDIO_INDEX_FILE_NAME: &str = "audio.jsonl";
/// Байты звука подряд, как их отдал микрофон.
pub const AUDIO_BYTES_FILE_NAME: &str = "audio.pcm";

/// Хвост имени журнала сцены. Журнал лежит в каталоге сцены (E85) и называется `<номер сцены>.journal.jsonl`; имя
/// ему даёт приложение, а у сцены, оборванной сбоем, связи с журналом в манифесте нет, и читатель находит его
/// по этому правилу.
pub const JOURNAL_FILE_SUFFIX: &str = ".journal.jsonl";

/// Хвост имени заголовка сегмента: по нему читатель оборванной сцены находит сегменты.
pub(crate) const SEGMENT_HEADER_SUFFIX: &str = ".segment.json";

/// Заголовок сегмента, например `main-0000.segment.json`.
pub(crate) fn segment_header_name(segment: SegmentId) -> String {
    format!("{segment}{SEGMENT_HEADER_SUFFIX}")
}

/// Байты кадров сегмента, например `main-0000.frames.bin`.
pub(crate) fn frames_file_name(segment: SegmentId) -> String {
    format!("{segment}.frames.bin")
}

/// Индекс кадров сегмента, например `main-0000.frames.jsonl`.
pub(crate) fn frame_index_name(segment: SegmentId) -> String {
    format!("{segment}.frames.jsonl")
}

/// Полные ответы камеры на кадры сегмента подряд, например `main-0000.results.bin`.
pub(crate) fn results_file_name(segment: SegmentId) -> String {
    format!("{segment}.results.bin")
}

/// Хвост имени описания камеры.
pub(crate) const CAMERA_DESCRIPTION_SUFFIX: &str = ".description.bin";

/// Описание камеры целиком, например `camera-2.description.bin`.
pub(crate) fn camera_description_file_name(camera: &CameraName) -> String {
    format!("camera-{}{CAMERA_DESCRIPTION_SUFFIX}", camera.as_str())
}

/// Начало и хвост имени снимка части конфигурации: между ними — имя части.
pub(crate) const CONFIG_FILE_PREFIX: &str = "config-";
pub(crate) const CONFIG_FILE_SUFFIX: &str = ".json";

/// Снимок части конфигурации, например `config-app-settings.json`.
pub(crate) fn config_file_name(part: &ConfigPart) -> String {
    format!("{CONFIG_FILE_PREFIX}{part}{CONFIG_FILE_SUFFIX}")
}

/// Имя без пути: файл лежит прямо в каталоге сцены. Имена из чужого манифеста не должны увести за его пределы.
pub(crate) fn is_plain_file_name(name: &str) -> bool {
    let mut components = std::path::Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(only)), None) if only == name
    )
}

/// Файл сцены и место в нём: каждая ошибка и каждая находка проверки несёт его.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScenePlace {
    pub file: String,
    pub location: Location,
}

impl ScenePlace {
    pub(crate) fn whole(file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            location: Location::Whole,
        }
    }

    pub(crate) fn line(file: impl Into<String>, line_number: u64) -> Self {
        Self {
            file: file.into(),
            location: Location::Line(line_number),
        }
    }

    pub(crate) fn offset(file: impl Into<String>, byte_offset: u64) -> Self {
        Self {
            file: file.into(),
            location: Location::Offset(byte_offset),
        }
    }
}

impl fmt::Display for ScenePlace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_place(formatter, &self.file, self.location)
    }
}
