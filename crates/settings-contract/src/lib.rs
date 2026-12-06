//! Нейтральный словарь настроек Fasticamera (решения 346–353).
//!
//! Здесь только типы и проверка значений: что можно выбрать, какие значения допустимы и
//! какое умолчание у каждого пункта. Хранение файла и запись — в `app-config`, экраны — в
//! `camera-screen`. Принцип тот же, что у `look-contract`: непроверенное значение не
//! существует (качество, секунды таймера, поправка EV — newtype с `try_from`), поэтому
//! экран и файл на диске проходят одну и ту же проверку.
//! Crate — лист графа: не зависит ни от одного crate-а проекта.

mod advanced;
mod aids;
mod change;
mod denoise;
mod exposure;
mod look;
mod photo;
mod preserve;
mod quality;
mod recorder;
mod settings;
mod snapshot;
mod timer;
mod white;

pub use advanced::{AdvancedSettings, LensShadingSetting, MediaFolder, MeteringOwner, ShadingStrength};
pub use aids::{Aid, FeedbackSettings, FramingAids, Haptics};
pub use change::{ApplyMoment, RejectionReason, SettingChange, SettingItem, SettingRejected};
pub use denoise::{
    AutoDenoisePresetSetting, DenoiseLayerToggle, DenoiseModeSetting, DenoisePolicySetting, DenoiseSettings,
    DenoiseStrengthSetting, ImageAlignmentSetting,
};
pub use exposure::{
    EvRange, EvStep, ExposureSettings, FlickerProtection, LowLightIsoThreshold, LowLightMaxShutter,
    LowLightPrioritySetting,
};
pub use look::{BuiltinLook, LookSettings, StartupPreset, UserPresetKey};
pub use photo::{DngModeSetting, FrontMirror, PhotoFormat, PhotoSettings};
pub use preserve::{Preserve, PreserveSettings, RememberedAspect, RememberedRaw, RestoredShooting, ShootingMemory};
pub use quality::{
    DEFAULT_ENCODER_QUALITY, EncoderQuality, EncoderQualityError, ExposureBiasError, ExposureBiasEv,
    MAX_ENCODER_QUALITY, MAX_EXPOSURE_BIAS_EV, MIN_ENCODER_QUALITY,
};
pub use recorder::{RecorderSettings, SeriesLength};
pub use settings::AppSettings;
pub use snapshot::{PersistenceState, SaveRefusal, SettingsGeneration, SettingsSnapshot, SettingsWarning};
pub use timer::{ALLOWED_TIMER_SECONDS, TimerSeconds, TimerSecondsError, TimerSlots, TimerSlotsDraft, TimerSlotsError};
pub use white::{ThumbSide, WhiteFollowSpeed, WhiteOnReturn, WhiteSettings};
