//! Продуктовый модуль видеозаписи приложения (`video-output` + `render-loop` + `camera-core` + `android-shell`).
//!
//! Узлы:
//! * [`lifecycle`] — сигнал автосохранения (`A2`) при сворачивании (`Paused`), вытеснении и критическом тепле (`VD2`);
//! * [`still_worker`] — фото во время видеозаписи (`VD19` / A1) из живого `VideoFastIsp` в MediaStore без сброса видеопотока;
//! * [`arming`] — взвод видеопути (D1, P2): камера, 3A, OIS, look-ahead, `Dual-Cam`, цепочка рендера и возврат к базе;
//!   [`arming_plan`] — чистый план взвода; [`render_confirm`] — подтверждение команд рендером;
//! * [`live_orientation`] — пересылка поворота телефона взведённому превью без перевзвода (трекер + исходы);
//! * [`service`] — адаптеры портов `video-output` и фасад [`ProductVideoRecorder`]; [`service_start`] — старт записи.

pub mod arming;
pub mod arming_plan;
mod arming_pool;
mod arming_scene;
#[cfg(test)]
mod arming_stabilization_guard_tests;
mod arming_support;
#[cfg(test)]
mod arming_timing_tests;
pub mod audio_pipeline;
mod camera_activity;
mod camera_frames_watch;
pub mod dual_cam;
mod encoder_loss_watch;
pub mod encoder_output_packets;
pub mod encoder_port;
mod journal_labels;
mod journal_wire;
pub mod lifecycle;
pub mod live_orientation;
mod mov_audio_align;
mod mov_failure;
pub mod mov_session;
mod mov_video_journal;
pub mod muxer_choice;
mod packet_journaling;
pub mod pool_demand;
pub mod render_confirm;
pub mod service;
pub mod service_start;
pub mod stabilization;
pub mod start_failure;
mod start_journal;
pub mod still_worker;
pub mod system_mp4_packets;

pub use arming::{
    ArmOutcome, ArmedFormatCheck, ArmingTiming, DisarmOutcome, RENDER_TEARDOWN_MARGIN, VideoArmFailure, VideoArming,
};
pub use arming_plan::{ArmLifetime, CameraSetup, DualCamRequest, VideoArmRequest};
pub use arming_pool::{PoolDemandEffect, PoolShortfallCause};
pub use audio_pipeline::{AudioLiveControl, AudioPipelineSummary};
pub use camera_frames_watch::{VideoRecordingConfig, VideoRecordingConfigError};
pub use encoder_port::{ShellLifecycleGuard, ShellVideoEncoderPort, SystemBoottimeClock};
pub use lifecycle::VideoInterruptSignal;
pub use live_orientation::{LiveOrientationCounters, LiveOrientationOutcome, SendPhase};
pub use pool_demand::{
    ArmedPoolDemand, DEFAULT_PHOTO_STREAM_RATE, PhotoStreamRate, VideoPoolPlan, armed_pool_demand,
    photo_stream_baseline_demand, provision_photo_stream_baseline, stabilization_pool_reserve_demand,
};
pub use service::{PreviewArmError, ProductVideoRecorder, VideoStopOutcome};
pub use service_start::{RecordingStartParams, encoder_format_of};
pub use stabilization::{VideoStabilizationPlan, stabilization_pool_reserve_frames};
pub use start_failure::VideoStartFailure;
pub use still_worker::{
    VideoStillCaptureOutcome, VideoStillFormatChoice, VideoStillPlatformServices, start_video_still,
};
