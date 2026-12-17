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
//! | `gyro.jsonl`, `gravity.jsonl` | показания датчиков и их потери |
//! | `audio.pcm`, `audio.jsonl` | звук микрофона и индекс блоков |
//! | `config-*.json` | настройки, конфиг запуска, вид, профили устройства |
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
mod check;
mod config_part;
mod error;
mod files;
mod frame;
mod frame_line;
mod from_series;
mod line_file;
mod manifest;
mod manifest_file;
mod reader;
mod recording;
mod recovery;
mod segment;
mod segment_writer;
mod sensor_line;
mod sensor_reader;
mod sensor_writer;
#[cfg(feature = "synthetic-scene")]
pub mod synthetic;
mod tables;
mod timeline;
mod verify;
mod writer;

pub use audio_line::{AudioBlock, AudioFormat, AudioGap, AudioGapCause, AudioLine, AudioTimeSource, AudioTrackSummary};
pub use audio_reader::{AudioLines, SceneAudio};
pub use audio_writer::AudioBlockHeader;
pub use check::{RecordingReport, check_recording};
pub use config_part::{ConfigPart, InvalidProfileName, ProfileName};
pub use error::{SceneReadError, SceneWriteError};
pub use files::{AUDIO_BYTES_FILE_NAME, AUDIO_INDEX_FILE_NAME, GRAVITY_FILE_NAME, GYRO_FILE_NAME, ScenePlace};
pub use frame::{FrameBytes, SceneFrame};
pub use frame_line::{CameraLossBefore, SceneFrameLine};
pub use manifest::{
    ConfigFile, DataSync, FileSeal, GpuMemoryAtStart, InvalidSceneId, JournalLink, SCENE_FORMAT_VERSION, SceneCounters,
    SceneEnding, SceneId, SceneLimits, SceneManifest, SceneOutcome,
};
pub use reader::{FrameQuery, SceneCompletion, SceneFacts, SceneReader, SceneWarning};
pub use recording::{
    JournalAtClosing, SceneClosing, SceneFrameHeader, SceneFrameOutcome, SceneStart, SceneSummary, StreamSource,
};
pub use segment::{FrameEncoding, FrameSpan, SceneStream, SegmentFacts, SegmentHeader, SegmentId, SegmentOpening};
pub use sensor_line::{SensorLine, SensorLoss, SensorTrackSummary, TimedSample};
pub use sensor_reader::{SensorLines, SensorWindow};
pub use timeline::{GapKind, SceneGap, SceneItem, SceneTimeline, StreamBeginning, StreamTimeline};
pub use verify::{SceneProblem, SceneVerifyReport, SceneVerifyWarning, StreamReport, verify_scene};
pub use writer::SceneWriter;
