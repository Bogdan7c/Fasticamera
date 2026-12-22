//! `raw-frame-stream` — лизинг RAW-кадров камеры без копий (сессия 05, решение 40).
//!
//! # Зачем
//! Камера отдаёт ограниченное число буферов (`maxImages` у `AImageReader`). Каждый буфер
//! выдаётся потребителям «под расписку» — [`RawFrameLease`] — и возвращается камере только
//! явно: после fence GPU ([`RawFrameLease::release_after_gpu_fence`]) или как нетронутый
//! ([`RawFrameLease::release_unused`]). Забытый лизинг — утечка со счётчиком, а не возврат
//! (решение 43): мы не знаем, дочитал ли его GPU.
//!
//! # Кто с кем говорит
//! ```text
//! camera-android ──RawFrameProducer──▶ [RawFrameStream] ──ViewfinderFrames──▶ render-loop (раз в vsync)
//!   (кадры + результаты)                  спаривание,     ──SnapshotRingFrames──▶ (сессия 14)
//!                                          раздача,        ──LosslessFrames──▶ (запись серий)
//!                                          счётчики
//! ```
//! `camera-android` и `render-loop` знают только этот crate и словари, но не друг друга.
//!
//! # Инварианты
//! 1. Кадр раздаётся потребителям только с паспортом: метаданные из результата с **той же**
//!    меткой `SENSOR_TIMESTAMP` или честное «метаданных нет (причина)» (решение 42).
//! 2. Буфер возвращается производителю ровно один раз, когда последний лизинг возвращён;
//!    fence-ы всех потребителей передаются производителю вместе.
//! 3. Ни один вызов не ждёт другой поток: только короткие замки и атомарные счётчики.
//! 4. Каждый сброс посчитан: вытеснение «самым свежим», переполнение буфера видоискателя
//!    (решение 53), вытеснение из кольца, переполнение
//!    очереди «ни одного молча» (брак), исчерпание пула, неспаренные кадры и результаты.
//!    Кадры, которые камера вовсе не донесла (дыры в метках сенсора), — отдельный счёт
//!    [`CameraLossCounters`]; исчерпание пула потерей не является (кадр приходит позже).
//! 5. Своих часов у потока нет: `now` для сроков спаривания подаёт вызывающий, и ВСЕ вызывающие (бэкенд камеры
//!    в `offer_*`, рендер в `poll_for_vsync`/`peek_for_vsync`) обязаны брать его у одних часов порта
//!    ([`shell_contract::time_source::TimeSource::instant`]). Смесь часов сцены и настоящих отпустила бы кадр
//!    без метаданных слишком рано или не отпустила бы вовсе. Ожидание очереди без потерь
//!    ([`LosslessFrames::wait_next`]) — ожидание потока, оно идёт по настоящим часам.

mod config;
mod counters;
mod cpu_read;
mod lease;
mod lock_timing;
mod pool;
mod producer_frame;
mod ring_pick;
mod stream;
mod viewfinder_pacing;

pub use config::{
    DEFAULT_SNAPSHOT_RING_BUDGET_BYTES, MAX_VIDEO_LOOK_AHEAD_FRAMES, RawFrameStreamConfig, RawFrameStreamConfigError,
    VideoQueueDemand,
};
pub use counters::{CameraLossBeforeFrame, CameraLossCounters, RawStreamCounters};
pub use cpu_read::{CpuRead, CpuReadWanted};
pub use lease::RawFrameLease;
pub use lock_timing::{HubLockCounters, LOCK_HISTOGRAM_BUCKETS, LockTimeCounters};
pub use pool::{PoolPlan, ReaderPool, VideoPoolDemand};
pub use producer_frame::{ProducerFrame, ReleaseFences};
pub use ring_pick::{
    FlashRingPick, RingPick, RingPickRequest, RingPickWithPredecessors, RingSubstitutionReason, RingUnavailableReason,
};
pub use stream::{
    DefectReason, DiscardedFrames, FrameArrivalListener, JournalAttachment, LosslessFrames, LosslessPoll,
    LosslessQueuePlan, OfferOutcome, OfferedFrame, OverflowedFrame, RawFrameProducer, RawFrameStream, ReceiveStopped,
    ResultOutcome, SnapshotRingFrames, StandbyBegin, StandbyPromotion, StreamDefect, StreamEpoch, StreamInterruption,
    StreamInterruptionCause, StreamStart, ViewfinderFrames, ViewfinderPeek, ViewfinderPoll, ViewfinderQueueState,
    ViewfinderRoom,
};
pub use viewfinder_pacing::{JitterBufferConfig, ViewfinderPacing, ViewfinderPacingSwitch};
