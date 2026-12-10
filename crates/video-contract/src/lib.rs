//! Нейтральный словарь видеорежима Fasticamera (`video-contract`).
//!
//! Crate является листом графа зависимостей (не зависит ни от одного другого crate-а проекта):
//! здесь живут типы форматов, битрейта, стабилизации, звука, хранилища, Dual-Cam,
//! заделы `VA1`–`VA7` и детерминированный резолвер совместимости [`resolve`].

mod audio;
mod bitrate;
mod camera_fps;
mod dual_cam;
mod explain;
mod extensions;
mod format;
mod pip_layout;
mod range;
mod recording;
pub mod resolve;
mod source_frame;
mod stabilization;
mod stabilization_rules;
mod storage;

pub use audio::{
    AacBitrateKbps, AudioChannelLayout, AudioDspSettings, AudioFormat, AudioFormatKind, AudioGainDb, AudioGainError,
    AudioLimiterToggle, AudioPipelineMode, AudioQualityPreferences, AudioRecordingConfig, AudioRouteStatus,
    AudioSourceKind, MAX_AUDIO_GAIN_DB, MIN_AUDIO_GAIN_DB, PcmBitDepth, WindFilterHpf,
};
pub use bitrate::{
    BitrateLimitOutcome, BitratePreset, BitratePresetOutcome, MAX_MANUAL_BITRATE_MBPS, MIN_MANUAL_BITRATE_MBPS,
    MIN_VIDEO_BITRATE_KBPS, ManualBitrateError, ManualBitrateMbps, PresetFallbackReason, VideoBitrateError,
    VideoBitrateKbps, VideoDeviceLimits,
};
pub use camera_fps::{CameraFpsClamp, DUAL_CAM_MAX_FPS, VideoCaptureFacing, clamp_camera_fps};
pub use dual_cam::{
    DualCamSettings, DualCamToggle, DualCamWindowSource, MAX_PIP_SCALE, MIN_PIP_SCALE, NormalizedCoord,
    NormalizedCoordError, PipAspectRatio, PipGeometry, PipScale, PipScaleError,
};
pub use explain::{BitrateExplanation, HorizonExplanation, VideoProfileExplanation, explain_video_profile};
pub use extensions::{
    AssistantOverlayToggle, AudioClipping, AudioLevelError, AudioLevelSnapshot, DynamicFramingCenter,
    ExposureGroupRole, ExternalBufferKind, ExternalStageInsertionPoint, ExternalSyncMode, ExternalVideoStageDescriptor,
    FramingTrackToggle, FramingZoom, FramingZoomError, LinearDynamicRangeHint, LinearHeadroomError,
    LinearHeadroomStops, MAX_STAGE_ID_LEN, MAX_ZEBRA_IRE, MIN_AUDIO_DBFS, MIN_ZEBRA_IRE, StageId, StageIdError,
    VideoAssistantFlags, VideoFocusTargetSource, VideoFrameMetadataPassport, ZebraThresholdError, ZebraThresholdIre,
};
pub use format::{
    HdrStandard, HdrStandardOfProfile, LowLightFpsFloor, SlowMoBehavior, TorchVideoMode, VideoCodec, VideoColorMode,
    VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode,
};
pub use pip_layout::{
    PipRectNormalized, PipSafeMargins, PipSpringState, clamp_pip_geometry, compute_pip_rect, settle_pip_on_release,
};
pub use range::{Clamped, RangeClamp};
pub use recording::{RecordingState, VideoRecordingTelemetry, VideoStopReason};
pub use resolve::{
    ProfileAdjustment, ResolvedVideoProfile, VideoCameraRole, VideoCaptureKind, VideoProfileRequest,
    container_for_audio, resolve_video_profile,
};
pub use source_frame::{
    PhotoFrameShape, ShortAxisWindow, VideoSourceFrame, chain_extent_for_source_frame, file_window_in_photo_frame,
};
pub use stabilization::{
    HorizonBehavior, MAX_STABILIZATION_SENSITIVITY, MIN_STABILIZATION_SENSITIVITY, PanResponseCurve, StabilizationMode,
    StabilizationSensitivity, StabilizationSensitivityError, StabilizationSettings,
};
pub use stabilization_rules::{
    StabilizationAvailability, StabilizationUnavailable, nearest_available_stabilization, stabilization_availability,
};
pub use storage::{
    ContainerFormat, HARD_STOP_FREE_SPACE_BYTES, HARD_STOP_RESERVE_SECONDS, LowSpaceWarningThreshold, MAX_URI_REF_LEN,
    MIN_SEGMENT_SIZE_BYTES, Mp4MuxerBackend, RecordingSpaceEstimate, SegmentMaxBytes, SegmentPolicy, SegmentSizeError,
    SpaceStatus, StorageAvailability, StorageDestination, UriRef, UriRefError, effective_hard_stop_reserve_bytes,
};
