//! `camera-source` — шов между настольной сборкой и тем, что даёт ей кадры (план flight-recorder, `sim-08`, E94, FR84).
//!
//! Настольная сборка не предполагает, что кадры записаны. Она знает только этот контракт:
//!
//! * [`CameraSource`] — источник: бэкенд камеры, датчики, звук, профиль устройства;
//! * [`FrameMemory`] — память кадра, которую источник заполняет, а видеокарта читает (её даёт настольная сборка);
//! * [`NoticeBoard`] — доска пометок: чего источник не исполнил, чего у него нет, что с чем несравнимо;
//! * [`PlaybackTransport`] — управление воспроизведением. Это ВОЗМОЖНОСТЬ источника: у проигрывателя сцены она есть,
//!   у живой камеры ПК её не будет ([`CameraSource::transport`] вернёт `None`);
//! * часы источника ([`CameraSource::time`]): все сроки и метки приложения идут по ним;
//! * [`SteppedFeed`] — подача по шагам для пошагового водителя (`sim-10`). Тоже возможность источника с записанным
//!   материалом ([`CameraSource::stepped_feed`]).
//!
//! Первая реализация — проигрыватель сцены (`replay-camera`). Живой источник встанет за этот же контракт.
//!
//! На Android crate пустой: в APK он не входит, но стадия `clippy-android --workspace` его собирает.
#![cfg(not(target_os = "android"))]

pub mod frame_memory;
pub mod notice;
pub mod source;
pub mod stepping;
pub mod transport;

pub use frame_memory::{FrameBuffer, FrameMemory, FrameMemoryError, FrameMemoryLayout};
pub use notice::{Notice, NoticeBoard, NoticeKey, NoticeKind};
pub use source::{
    CameraSource, SourceDescription, SourceDevice, SourceEvent, SourceEventListener, SourceFrames, SourceServices,
    SourceSettings, StreamHistory,
};
pub use stepping::{
    MaterialFrame, MaterialSegment, NothingDue, OrderOutcome, PhoneTempoError, PhoneTempoRelease, SteppedFeed,
    TakeControlError, UpcomingFrame,
};
pub use transport::{
    EndOfMaterial, InvalidSpeed, PaceOutOfRange, PlaybackPace, PlaybackState, PlaybackStatus, PlaybackTransport,
    SpeedFactor, WarmUpState,
};
