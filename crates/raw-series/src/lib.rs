//! `raw-series` — единственный владелец формата записей RAW-кадров: запись, чтение, проверка.
//!
//! # Две версии одного формата
//! * **Версия 1 — серия**: короткая пачка кадров одного потока, длина задана заранее. Описана ниже.
//! * **Версия 2 — сцена** ([`scene`]): непрерывная запись с несколькими сегментами, второй камерой, датчиками,
//!   звуком и связью с журналом. Полное описание полей — `FORMAT.md` рядом с crate.
//!
//! Имя манифеста и маркер формата общие, версия отличает одно от другого. [`scene::SceneReader`] читает обе:
//! серия для него — сцена из одного сегмента. [`SeriesReader`] читает только серии.
//!
//! # Серия
//! Серия — это каталог `<series-id>/`:
//!
//! | файл | содержимое |
//! |---|---|
//! | `series.json` | манифест: формат и версия, происхождение, запрошенное, устройство, паспорт потока (с полной калибровкой виньетирования), раскладка буфера, области, метка начала, факты тепла и места, итог, счётчики, покрытие гироскопом |
//! | `frames.bin` | байты кадров подряд; кадр — конкатенация его областей в порядке манифеста |
//! | `frames.jsonl` | по строке на событие: `written` / `skipped` / `interrupted` |
//! | `gyro.jsonl` | по строке на показание гироскопа |
//!
//! Те же байты читают телефон («камера-проигрыватель»), стенд на ПК и проверка серии. Crate
//! ничего не знает про Android, GPU, лизинги и потоки: только байты, паспорта и файлы.
//!
//! # Точки входа
//! * запись: [`SeriesWriter`];
//! * чтение: [`SeriesReader`] (кадры отдаются с паспортом «как видел бы ISP» и областями, чей
//!   `row_stride_bytes` годится приёмнику ISP без пересчёта);
//! * проверка: [`verify`] и бинарь `raw-series-check <каталог>` (он понимает обе версии);
//! * запись конвейером из двух стадий: [`FrameStager`] (подготовка кадра в выровненную ячейку
//!   [`StagedFrame`], любой поток) и [`SeriesWriter::write_staged_frame`] (одна запись ячейки + журнал);
//! * контрольная сумма: [`crc32c`] (свой модуль, аппаратный путь + запасной).

pub mod crc32c;
pub mod durable;
pub mod error;
pub mod events;
mod format_version;
mod frame_bytes_reader;
mod frame_bytes_writer;
pub mod frames_io;
pub mod gyro;
pub mod layout;
pub mod manifest;
pub mod place;
pub mod reader;
mod record_writer;
pub mod reference;
pub mod scene;
mod sealed_json;
pub mod staged_frame;
pub mod stream_record;
pub mod verify;
pub mod writer;

pub use durable::DurableWrite;
pub use error::{SeriesReadError, SeriesWriteError};
pub use events::{FrameEvent, FrameIndex, Interruption, SkippedFrame, WrittenFrame};
pub use frames_io::{FramesIoFacts, FramesWriteMode, WriteAlignment};
pub use gyro::{GyroCoverage, GyroPolicy, GyroSlice, GyroSummary};
pub use layout::{BufferLayout, FrameRegion, LayoutError, RegionKind, RegionRequest};
pub use manifest::{
    CameraLostFrames, EnvironmentFacts, FORMAT_MARKER, FORMAT_VERSION, InterruptionCause, RecordingEnvironment,
    RequestedSeries, SeriesCounters, SeriesId, SeriesLength, SeriesManifest, SeriesOrigin, SeriesOutcome, SeriesStamp,
    SkipReason, ThermalFacts,
};
pub use place::Location;
pub use reader::{ReaderWarning, RecordedFrame, RecordedRegion, SeriesCompletion, SeriesReader};
pub use sealed_json::Checksum;
pub use staged_frame::{FrameStager, StagedFrame, StagedFrameFacts};
pub use verify::{VerifyProblem, VerifyReport, VerifyWarning, verify, verify_with_policy};
pub use writer::{ClosingFacts, FrameHeader, SeriesStart, SeriesSummary, SeriesTermination, SeriesWriter};
