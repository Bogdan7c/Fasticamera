//! Нейтральный словарь настроек Fasticamera (решения 346–353, план `video` сессия 01).
//!
//! Здесь только типы и проверка значений: что можно выбрать, какие значения допустимы и
//! какое умолчание у каждого пункта. Хранение файла и запись — в `app-config`, экраны — в
//! `camera-screen`. Принцип тот же, что у `look-contract`: непроверенное значение не
//! существует (качество, секунды таймера, поправка EV, битрейт, чувствительность — newtype с `try_from`),
//! поэтому экран и файл на диске проходят одну и ту же проверку.
//! Crate видит только словарь `video-contract` (решение `A5`).

mod advanced;
mod aids;
mod change;
mod debug;
mod debug_grid;
mod debug_layers;
mod debug_pause_preview;
mod debug_raw_scene;
mod debug_reference_frames;
mod debug_warp_grid;
mod denoise;
mod exposure;
mod look;
mod metering_period;
mod photo;
mod preserve;
mod quality;
mod settings;
mod snapshot;
mod timer;
mod video;
mod video_quick;
mod video_stabilization_rule;
mod white;

pub use advanced::{AdvancedSettings, LensShadingSetting, MediaFolder, MeteringOwner, ShadingStrength};
pub use aids::{Aid, FeedbackSettings, FramingAids, Haptics};
pub use change::{ApplyMoment, RejectionReason, SettingChange, SettingItem, SettingRejected};
pub use debug::{DebugSettings, FlightRecorderSwitch};
pub use debug_grid::{
    DEFAULT_SUMMARY_GRID_SIDE, MAX_SUMMARY_GRID_SIDE, MIN_SUMMARY_GRID_SIDE, SummaryGridSetting,
    SummaryGridSettingError,
};
pub use debug_layers::{DebugLayer, DebugLayerSelection, DebugLayerSet, LayerSwitch};
pub use debug_pause_preview::{PAUSE_PREVIEW_DEFAULT, PausePreviewSwitch};
pub use debug_raw_scene::RawSceneSwitch;
pub use debug_reference_frames::ReferenceFramesSwitch;
pub use debug_warp_grid::WarpGridSetting;
pub use denoise::{
    AutoDenoisePresetSetting, DenoiseLayerToggle, DenoiseModeSetting, DenoisePolicySetting, DenoiseSettings,
    DenoiseStrengthSetting, ImageAlignmentSetting,
};
pub use exposure::{
    EvRange, EvStep, ExposureSettings, FlickerProtection, LowLightIsoThreshold, LowLightMaxShutter,
    LowLightPrioritySetting,
};
pub use look::{BuiltinLook, LookSettings, StartupPreset, UserPresetKey};
pub use metering_period::{
    DEFAULT_METERING_PERIOD, MAX_METERING_PERIOD, MIN_METERING_PERIOD, MeteringPeriod, MeteringPeriodError,
};
pub use photo::{DngModeSetting, FrontMirror, PhotoFormat, PhotoSettings};
pub use preserve::{Preserve, PreserveSettings, RememberedAspect, RememberedRaw, RestoredShooting, ShootingMemory};
pub use quality::{
    DEFAULT_ENCODER_QUALITY, EncoderQuality, EncoderQualityError, ExposureBiasError, ExposureBiasEv,
    MAX_ENCODER_QUALITY, MAX_EXPOSURE_BIAS_EV, MIN_ENCODER_QUALITY,
};
pub use settings::AppSettings;
pub use snapshot::{PersistenceState, SaveRefusal, SettingsGeneration, SettingsSnapshot, SettingsWarning};
pub use timer::{ALLOWED_TIMER_SECONDS, TimerSeconds, TimerSecondsError, TimerSlots, TimerSlotsDraft, TimerSlotsError};
pub use video::{
    AutoLowLightFpsSetting, LockCameraSetting, MotionShutterCapSetting, VideoRecordSoundSetting, VideoSettings,
};
pub use video_contract::{
    AacBitrateKbps, AudioChannelLayout, AudioDspSettings, AudioFormat, AudioFormatKind, AudioGainDb, AudioGainError,
    AudioLimiterToggle, AudioPipelineMode, AudioQualityPreferences, AudioRecordingConfig, AudioSourceKind,
    BitrateExplanation, BitrateLimitOutcome, BitratePreset, BitratePresetOutcome, Clamped, DualCamSettings,
    DualCamToggle, DualCamWindowSource, HARD_STOP_FREE_SPACE_BYTES, HdrStandard, HdrStandardOfProfile, HorizonBehavior,
    HorizonExplanation, LowLightFpsFloor, LowSpaceWarningThreshold, ManualBitrateError, ManualBitrateMbps,
    Mp4MuxerBackend, NormalizedCoord, NormalizedCoordError, PanResponseCurve, PcmBitDepth, PipAspectRatio, PipGeometry,
    PipScale, PipScaleError, PresetFallbackReason, RangeClamp, SlowMoBehavior, SpaceStatus, StabilizationAvailability,
    StabilizationMode, StabilizationSensitivity, StabilizationSensitivityError, StabilizationSettings,
    StabilizationUnavailable, StorageDestination, TorchVideoMode, UriRef, UriRefError, VideoBitrateError,
    VideoBitrateKbps, VideoCodec, VideoColorMode, VideoColorProfile, VideoFps, VideoProfileExplanation,
    VideoResolution, ViewAssistMode, WindFilterHpf,
};
pub use video_quick::{VideoQuickChoice, VideoQuickDefaults, VideoQuickGroup};
pub use video_stabilization_rule::StabilizationFallback;
pub use white::{ThumbSide, WhiteFollowSpeed, WhiteOnReturn, WhiteSettings};
