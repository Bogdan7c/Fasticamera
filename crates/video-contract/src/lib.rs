//! Нейтральный словарь видеорежима Fasticamera (`video-contract`).
//!
//! Crate является листом графа зависимостей (не зависит ни от одного другого crate-а проекта):
//! здесь живут типы форматов, битрейта, стабилизации, звука, хранилища, Dual-Cam,
//! заделы `VA1`–`VA7` и детерминированный резолвер совместимости [`resolve`].

mod audio;
mod bitrate;
mod dual_cam;
mod extensions;
mod format;
mod pip_layout;
mod recording;
pub mod resolve;
mod stabilization;
mod storage;

pub use audio::{
    AacBitrateKbps, AudioChannelLayout, AudioDspSettings, AudioFormat, AudioGainDb, AudioGainError, AudioLimiterToggle,
    AudioPipelineMode, AudioRecordingConfig, AudioRouteStatus, AudioSourceKind, MAX_AUDIO_GAIN_DB, MIN_AUDIO_GAIN_DB,
    PcmBitDepth, WindFilterHpf,
};
pub use bitrate::{
    BitratePreset, MAX_MANUAL_BITRATE_MBPS, MIN_MANUAL_BITRATE_MBPS, MIN_VIDEO_BITRATE_KBPS, ManualBitrateError,
    ManualBitrateMbps, VideoBitrateError, VideoBitrateKbps, VideoDeviceLimits,
};
pub use dual_cam::{
    DualCamSettings, DualCamToggle, DualCamWindowSource, MAX_PIP_SCALE, MIN_PIP_SCALE, NormalizedCoord,
    NormalizedCoordError, PipAspectRatio, PipGeometry, PipScale, PipScaleError,
};
pub use extensions::{
    AssistantOverlayToggle, AudioClipping, AudioLevelError, AudioLevelSnapshot, DynamicFramingCenter,
    ExposureGroupRole, ExternalBufferKind, ExternalStageInsertionPoint, ExternalSyncMode, ExternalVideoStageDescriptor,
    FramingTrackToggle, FramingZoom, FramingZoomError, LinearDynamicRangeHint, LinearHeadroomError,
    LinearHeadroomStops, MAX_STAGE_ID_LEN, MAX_ZEBRA_IRE, MIN_AUDIO_DBFS, MIN_ZEBRA_IRE, StageId, StageIdError,
    VideoAssistantFlags, VideoFocusTargetSource, VideoFrameMetadataPassport, ZebraThresholdError, ZebraThresholdIre,
};
pub use format::{
    SlowMoBehavior, TorchVideoMode, VideoCodec, VideoColorProfile, VideoFps, VideoResolution, ViewAssistMode,
};
pub use pip_layout::{
    PipRectNormalized, PipSafeMargins, PipSpringState, clamp_pip_geometry, compute_pip_rect, settle_pip_on_release,
};
pub use recording::{RecordingState, VideoRecordingTelemetry, VideoStopReason};
pub use resolve::{
    ProfileAdjustment, ResolvedVideoProfile, VideoCameraRole, VideoCaptureKind, VideoProfileRequest,
    container_for_audio, resolve_video_profile,
};
pub use stabilization::{
    HorizonBehavior, PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSensitivityError,
    StabilizationSettings,
};
pub use storage::{
    ContainerFormat, HARD_STOP_FREE_SPACE_BYTES, HARD_STOP_RESERVE_SECONDS, LowSpaceWarningThreshold, MAX_URI_REF_LEN,
    MIN_SEGMENT_SIZE_BYTES, Mp4MuxerBackend, RecordingSpaceEstimate, SegmentMaxBytes, SegmentPolicy, SegmentSizeError,
    SpaceStatus, StorageAvailability, StorageDestination, UriRef, UriRefError, effective_hard_stop_reserve_bytes,
};
