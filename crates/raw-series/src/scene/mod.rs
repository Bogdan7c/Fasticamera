//! Сцена: версия 2 формата серии — непрерывная запись с сегментами, двумя камерами, датчиками и звуком.
//!
//! Полное описание каждого файла и каждого поля — `FORMAT.md` рядом с crate; тест сверяет его с тем, что
//! пишет код. Здесь — карта.
//!
//! | файл | содержимое |
//! |---|---|
//! | `series.json` | манифест: кто, чем и с какими пределами писал, чем кончилось, сегменты, итоги, печати файлов |
//! | `main-0000.segment.json` | заголовок сегмента: паспорт потока, раскладка кадра, почему сегмент начался |
//! | `main-0000.frames.bin` | байты кадров сегмента подряд |
//! | `main-0000.frames.jsonl` | индекс: строка на кадр с полным ответом камеры и пометкой потери |
//! | `secondary-0000.*` | то же для второй камеры |
//! | `main-0000.results.bin` | полные ответы камеры на кадры сегмента подряд («капли») |
//! | `gyro.jsonl`, `gravity.jsonl`, `accel.jsonl`, `gyro-uncal.jsonl`, `accel-uncal.jsonl`, `sensor-*.jsonl` | показания датчиков и их потери |
//! | `camera-<имя>.description.bin` | описание камеры целиком |
//! | `audio.pcm`, `audio.jsonl` | звук микрофона и индекс блоков |
//! | `config-*.json` | настройки, конфиг запуска, вид, белое, профили устройства, версии |
//! | журнал | файл журнала; имя и сумма — в манифесте |
//!
//! # Точки входа
//! * запись: [`SceneWriter`];
//! * чтение: [`SceneReader`] — и сцены, и серии версии 1; лента кадров с дырами — [`SceneTimeline`];
//! * проверка: [`verify_scene`], для любой версии — [`check_recording`].
//!
//! Crate не знает ни о журнале (только имя и сумма файла), ни о движке камеры, ни о рендере.

mod audio_line;
mod audio_reader;
mod audio_writer;
mod camera_description;
mod check;
mod config_part;
mod error;
mod files;
mod frame;
mod frame_line;
mod from_series;
pub(crate) mod line_file;
mod manifest;
mod manifest_file;
mod memory;
mod raw_result;
mod reader;
mod recording;
mod recovery;
mod segment;
mod segment_writer;
mod sensor;
mod sensor_hub;
mod sensor_line;
mod sensor_reader;
mod sensor_typed;
mod sensor_writer;
#[cfg(feature = "synthetic-scene")]
pub mod synthetic;
mod tables;
mod timeline;
mod verify;
mod warm_up;
mod writer;

pub use audio_line::{AudioBlock, AudioFormat, AudioGap, AudioGapCause, AudioLine, AudioTimeSource, AudioTrackSummary};
pub use audio_reader::{AudioLines, SceneAudio};
pub use audio_writer::AudioBlockHeader;
pub use camera_description::{CameraDescriptionFile, CameraName, InvalidCameraName};
pub use check::{RecordingReport, check_recording};
pub use config_part::{ConfigPart, InvalidProfileName, ProfileName};
pub use error::{SceneReadError, SceneWriteError};
pub use files::{
    ACCEL_FILE_NAME, ACCEL_UNCAL_FILE_NAME, AUDIO_BYTES_FILE_NAME, AUDIO_INDEX_FILE_NAME, GRAVITY_FILE_NAME,
    GYRO_FILE_NAME, GYRO_UNCAL_FILE_NAME, JOURNAL_FILE_SUFFIX, ScenePlace,
};
pub use frame::{FrameBytes, SceneFrame};
pub use frame_line::{CameraLossBefore, RawResultRef, SceneFrameLine};
pub use manifest::{
    ClosingCounters, ConfigFile, DataSync, FileSeal, InvalidSceneId, JournalLink, SCENE_FORMAT_VERSION, SceneCounters,
    SceneEnding, SceneId, SceneLimits, SceneManifest, SceneOutcome, SensorTrackRecord,
};
pub use memory::{InvalidMemoryOwner, KeptReason, MemoryKept, MemoryOwner, MemoryReset, SceneFrameRef, SceneMemory};
pub use raw_result::RawResultBlob;
pub use reader::{
    CameraDescriptionText, CheckedBytes, ConfigText, FrameQuery, JournalFile, SceneCompletion, SceneFacts, SceneReader,
    SceneWarning, SealCheck,
};
pub use recording::{
    JournalAtClosing, SceneCapacity, SceneClosing, SceneFrameHeader, SceneFrameOutcome, SceneStart, SceneSummary,
    StreamSource,
};
pub use segment::{
    FrameEncoding, FrameSpan, FramesNotRecorded, InvalidFramesNotRecorded, SceneStream, SegmentFacts, SegmentHeader,
    SegmentId, SegmentOpening,
};
pub use sensor::{
    InvalidSensorDescriptor, MAX_SENSOR_VALUES, SensorDescriptor, SensorKind, SensorReporting, SensorSample,
    SensorStreamId, SensorValues, TooManySensorValues,
};
pub use sensor_line::{SensorLine, SensorLoss, SensorTrackSummary};
pub use sensor_reader::{SceneSensor, SensorLines, SensorWindow};
pub use timeline::{GapKind, SceneGap, SceneItem, SceneTimeline, StreamBeginning, StreamTimeline};
pub use verify::{SceneProblem, SceneVerifyReport, SceneVerifyWarning, StreamReport, verify_scene};
pub use warm_up::{SceneWarmUp, WarmUpEnd, WarmUpPlan, WarmUpRecord};
pub use writer::SceneWriter;
