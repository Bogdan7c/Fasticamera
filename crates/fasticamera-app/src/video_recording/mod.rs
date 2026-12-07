//! Продуктовый модуль видеозаписи приложения (`video-output` + `render-loop` + `camera-core` + `android-shell`).
//!
//! Узлы:
//! * [`lifecycle`] — сигнал автосохранения (`A2`) при сворачивании (`Paused`), вытеснении и критическом тепле (`VD2`);
//! * [`still_worker`] — фото во время видеозаписи (`VD19` / A1) из живого `VideoFastIsp` в MediaStore без сброса видеопотока;
//! * [`service`] — адаптеры портов `video-output` и фасад [`ProductVideoRecorder`].

pub mod lifecycle;
pub mod service;
pub mod still_worker;

pub use lifecycle::VideoInterruptSignal;
pub use service::{
    ProductVideoRecorder, ShellLifecycleGuard, ShellVideoEncoderPort, SystemBoottimeClock, VideoStopOutcome,
};
pub use still_worker::{
    VideoStillCaptureOutcome, VideoStillFormatChoice, VideoStillPlatformServices, start_video_still,
};
