//! Продуктовый модуль видеозаписи приложения (`video-output` + `render-loop` + `camera-core` + `android-shell`).
//!
//! Узлы:
//! * [`lifecycle`] — сигнал автосохранения (`A2`) при сворачивании (`Paused`), вытеснении и критическом тепле (`VD2`);
//! * [`still_worker`] — фото во время видеозаписи (`VD19` / A1) из живого `VideoFastIsp` в MediaStore без сброса видеопотока;
//! * [`service`] — адаптеры портов `video-output` и фасад [`ProductVideoRecorder`].

pub mod audio_pipeline;
pub mod dual_cam;
pub mod encoder_port;
pub mod lifecycle;
pub mod mov_session;
pub mod service;
pub mod stabilization;
pub mod still_worker;

pub use audio_pipeline::{AudioLiveControl, AudioPipelineSummary};
pub use encoder_port::{ShellLifecycleGuard, ShellVideoEncoderPort, SystemBoottimeClock};
pub use lifecycle::VideoInterruptSignal;
pub use service::{ProductVideoRecorder, VideoStopOutcome};
pub use stabilization::{
    ACTIVE_STABILIZATION_MARGIN_CELLS, DEFAULT_STABILIZATION_LOOK_AHEAD_FRAMES, VideoStabilizationPlan,
};
pub use still_worker::{
    VideoStillCaptureOutcome, VideoStillFormatChoice, VideoStillPlatformServices, start_video_still,
};
