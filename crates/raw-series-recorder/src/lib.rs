//! `raw-series-recorder` — рекордер сцены RAW: записывает сцену (формат версии 2, `raw_series::scene`) ВО ВРЕМЯ
//! съёмки на телефоне.
//!
//! ```text
//!  камера ─▶ RawFrameStream ─LosslessFrames─▶ поток кадров (стадия A, по одному на камеру)
//!               │ (очередь «ни одного молча»)      │ граница S → копия в ячейку + CRC → кадр сразу камере
//!               └─▶ видоискатель (как обычно)      ▼
//!   звук ─▶ AudioSender ───────────────▶ один упорядоченный канал команд
//!   сброс памяти от рендера ───────────▶            │
//!                                                   ▼
//!                      поток записи (стадия B, владелец писателя): кадры, звук, память, датчики по таймеру
//!                                                   ▼
//!                                       raw-series::scene::SceneWriter ─▶ каталог сцены
//! ```
//!
//! # Кто чем владеет
//! * `raw-series` владеет форматом: раскладка файлов, области, CRC, правила порядка. Рекордер формата не знает.
//! * `raw-frame-stream` владеет лизингами и очередью. Рекордер возвращает КАЖДЫЙ вынутый кадр (страж
//!   `lease_guard` делает это при ошибке и панике).
//! * Рекордер владеет границей старта, потоками записи, причиной конца сцены, событиями сцены в журнале и
//!   снимком состояния для экрана.
//! * Платформа приходит портами ([`ports`]): чтение буфера, место, часы, накопитель.
//!
//! # Жизнь сцены
//! 1. [`prepare()`]: всё дорогое заранее — проверка места, каталог и писатель, части настроек, описания камер,
//!    датчики; приём кадров включается последним шагом, кадры до границы возвращаются камере сразу.
//! 2. Граница (E98): приложение выбирает номер S впереди, [`PreparedScene::propose_gate`] придерживает кадры ≥ S
//!    копиями, [`PreparedScene::confirm_gate`] пускает их в запись, [`PreparedScene::cancel_gate`] отдаёт назад.
//! 3. Запись: разгон (FR85) отмечается на первом кадре основного потока с меткой ≥ первая + `warm_up`.
//!    Сцена кончается ОДНОЙ причиной (`end_latch`): первая назначенная побеждает.
//! 4. Закрытие в два шага (E85): [`PreparedScene::stop`] → [`StoppedScene`]; приложение закрывает журнал и зовёт
//!    [`StoppedScene::finish`].
//!
//! Без рекордера нет ни потоков, ни очереди без потерь, ни ячеек: всё это рождается в `prepare`.

pub mod capacity;
mod cells;
pub mod config;
mod end_latch;
mod environment;
mod frame_staging;
mod frame_timing;
mod frames_file;
pub mod gate;
mod lease_guard;
mod limits;
pub mod parts;
pub mod ports;
pub mod prepare;
mod reference_lane;
pub mod refusal;
pub mod run_report;
pub mod scene;
pub mod sensor_feed;
mod sensor_lane;
mod shared;
pub mod status;
pub mod stopped;
mod stream_break;
mod stream_change;
mod stream_notes;
mod stream_worker;
mod timed_sink;
mod writer_commands;
mod writer_stage;

pub use capacity::{NominalStream, nominal_useful_capacity, record_bytes_per_frame};
pub use config::{ReferenceFramesConfig, SceneRecorderConfig, SceneRecorderConfigError};
pub use frames_file::DIRECT_IO_BLOCK_BYTES;
pub use gate::{GateError, GateStatus, PauseError};
pub use parts::{ConfigSnapshot, ReferenceTrackRequest, SceneParts, ScenePorts, StreamInput};
pub use ports::{
    DatePort, FileFramesStorage, FrameBytes, FrameBytesPort, FrameReadFailure, FramesStoragePort, FreeSpaceError,
    FreeSpacePort, StreamLossPort, StreamLossTotals,
};
pub use prepare::prepare;
pub use reference_lane::{ReferenceInput, ReferencePixelSource, ReferenceTally};
pub use refusal::PrepareRefusal;
pub use run_report::{
    PhaseSummary, RecorderCosts, RecorderRunReport, SensorCount, SensorOutcome, SensorReading, StageCosts,
    SubscriptionRejects, WriterCosts,
};
pub use scene::{PreparedScene, StopError, StopReason};
pub use sensor_feed::{SensorFeed, SensorFeedError, describe_raw_sensor};
pub use status::{RecorderCounters, ScenePhase, SceneSnapshot, StreamTotals};
pub use stopped::StoppedScene;
pub use writer_commands::{AudioBlockInput, AudioPushOutcome, AudioSender, SceneClosed};
