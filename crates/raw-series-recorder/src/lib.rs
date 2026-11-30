//! `raw-series-recorder` — рекордер серий RAW-кадров: владеет серией ВО ВРЕМЕНИ.
//!
//! ```text
//!  камера ──▶ RawFrameStream ──LosslessFrames──▶ поток `fasticamera-raw-series`
//!                 │ (очередь «ни одного молча»)       │  порт: байты буфера процессором
//!                 └──▶ видоискатель (как обычно)      ▼
//!                                             raw-series::SeriesWriter ──▶ каталог серии
//! ```
//!
//! # Кто чем владеет
//! * `raw-series` владеет форматом: раскладка файлов, области, CRC. Рекордер ничего не знает про байты файлов.
//! * `raw-frame-stream` владеет лизингами и очередью. Рекордер возвращает КАЖДЫЙ вынутый кадр (страж
//!   [`lease_guard`] делает это и при ошибке, и при панике записи).
//! * Рекордер владеет: командой «начать», потоком записи, окном серии по меткам сенсора, правилом
//!   «потеря названа явно», исходом серии, статусом для плашки и сценария.
//! * Платформа приходит портами ([`ports`]): чтение буфера, место, часы, накопитель. Android-реализации — в приложении.
//!
//! # Жизнь серии
//! 1. `begin` занимает рекордер (`Busy`, если занят), включает приём и ждёт ПЕРВЫЙ кадр: по нему
//!    известны камера, раскладка буфера, размер кадра и частота. Дальше проверка места
//!    (`NotEnoughSpace` без каталога) и создание каталога (`Started`).
//! 2. Цикл (конвейер из двух стадий, скорость = максимум из копии и записи, а не их сумма):
//!    стадия A (поток `fasticamera-raw-series`): кадр → порт читает байты → копия в выровненную ячейку
//!    и CRC → кадр СРАЗУ камере → ячейка стадии B; стадия B ([`flash_stage`], поток
//!    `fasticamera-raw-series-flash`) владеет писателем серии и пишет ячейки по порядку, возвращая
//!    их в пул (`RecorderConfig::staging_slots`). Все события журнала (пропуски, прерывания,
//!    гироскоп, итог) идут через один упорядоченный канал стадии B. Ошибка записи останавливает
//!    стадию B: серия закрывается исходом `OutOfSpace`/`WriteFailed`, а подготовленные, но не
//!    записанные кадры в журнал не попадают (их число — в логе). Брак очереди → пропуск
//!    `QueueOverflow`; ошибка чтения → пропуск `BufferReadFailed`; прерывание потока → исход «оборвана».
//! 3. Закрытие: приём выключен, брак назван, хвост гироскопа дописан, манифест с исходом записан.
//!
//! Длина серии считается по меткам СЕНСОРА и номерам потока, а не по стенным часам.

mod begin;
pub mod config;
mod crops;
mod environment;
mod flash_stage;
mod frame_timing;
mod frames_file;
mod gyro_feed;
pub mod handle;
mod lease_guard;
pub mod ports;
pub mod request;
mod series;
mod series_name;
pub mod status;
mod window;
mod worker;

pub use config::{RecorderConfig, RecorderConfigError};
pub use frames_file::DIRECT_IO_BLOCK_BYTES;
pub use handle::{RecorderHandle, RecorderParts, RecorderStartError, SeriesRecorder};
pub use ports::{
    FileFramesStorage, FrameBytes, FrameBytesPort, FrameReadFailure, FramesStoragePort, FreeSpaceError, FreeSpacePort,
    LocalDateTime, StreamLossPort, StreamLossTotals, WallClockPort, WallClockReading,
};
pub use request::{
    BeginOutcome, CropPlacement, CropRequest, CropSize, RegionPlan, SeriesRequest, SeriesTarget, UnavailableReason,
};
pub use status::{GyroTailState, LastSeries, RecorderStatus, RecordingProgress, SeriesResult};
