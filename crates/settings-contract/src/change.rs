//! Намерения изменения настроек: экран шлёт [`SettingChange`], владелец решает, что с ним делать.

use crate::advanced::{LensShadingSetting, MediaFolder, MeteringOwner};
use crate::aids::{Aid, Haptics};
use crate::denoise::{
    AutoDenoisePresetSetting, DenoiseLayerToggle, DenoiseModeSetting, DenoisePolicySetting, DenoiseStrengthSetting,
    ImageAlignmentSetting,
};
use crate::exposure::{
    EvRange, EvStep, FlickerProtection, LowLightIsoThreshold, LowLightMaxShutter, LowLightPrioritySetting,
};
use crate::look::StartupPreset;
use crate::photo::{DngModeSetting, FrontMirror, PhotoFormat};
use crate::preserve::Preserve;
use crate::quality::EncoderQuality;
use crate::recorder::SeriesLength;
use crate::timer::TimerSlotsDraft;
use crate::white::{ThumbSide, WhiteFollowSpeed, WhiteOnReturn};

/// Когда изменение настройки начинает работать.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApplyMoment {
    /// Сразу.
    Immediately,
    /// Со следующего снимка (идущий снимок не меняется).
    NextShot,
    /// При следующем запуске приложения.
    NextLaunch,
}

/// Идентификатор пункта настроек (по одному на пункт экрана).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingItem {
    /// Формат фото.
    PhotoFormat,
    /// Режим DNG (нетронутый / очищенный).
    DngMode,
    /// Качество HEIF.
    HeifQuality,
    /// Зеркало фронталки.
    MirrorFront,
    /// Защита от мерцания.
    Flicker,
    /// Шаг EV.
    EvStep,
    /// Размах EV.
    EvRange,
    /// Приоритет частоты кадров / выдержки в темноте.
    LowLightPriority,
    /// Порог ISO до снижения частоты кадров в темноте.
    LowLightIsoThreshold,
    /// Потолок авто-выдержки фото в темноте.
    LowLightMaxShutter,
    /// Белое при возврате.
    WhiteOnReturn,
    /// Скорость слежения за белым.
    WhiteFollowSpeed,
    /// Сторона кнопки белого.
    WhiteButtonSide,
    /// Пресет при запуске.
    StartupPreset,
    /// Слоты таймера.
    TimerSlots,
    /// Сохранять aspect.
    PreserveAspect,
    /// Сохранять RAW.
    PreserveRaw,
    /// Сохранять EV.
    PreserveExposure,
    /// Сетка.
    Grid,
    /// Уровень.
    Level,
    /// Вибро-отклик.
    Haptics,
    /// Качество JPEG.
    JpegQuality,
    /// Коррекция виньетирования.
    LensShading,
    /// Кто замеряет экспозицию.
    Metering,
    /// Папка снимков.
    MediaFolder,
    /// Длина серии записи RAW.
    SeriesLength,
    /// Политика шумодава (Auto / Manual).
    DenoisePolicy,
    /// Пресет авто-политики шумодава (Balanced / Quality / Eco).
    DenoiseAutoPreset,
    /// Режим шумодава превью и видео.
    DenoisePreviewMode,
    /// Режим шумодава снимка.
    DenoisePhotoMode,
    /// Общая сила шумодава (Light / Standard / Strong).
    DenoiseStrength,
    /// Уточнение совмещения кадров по картинке.
    DenoiseImageAlignment,
    /// Ручной тумблер коррекции горячих пикселей.
    DenoiseHotPixels,
    /// Ручной тумблер временного слоя CR5.
    DenoiseTemporal,
    /// Ручной тумблер пространственного прохода.
    DenoiseSpatial,
}

impl SettingItem {
    /// Когда изменение пункта вступает в силу (экран показывает подсказку «со следующего снимка»).
    pub const fn apply_moment(self) -> ApplyMoment {
        match self {
            Self::PhotoFormat
            | Self::DngMode
            | Self::HeifQuality
            | Self::JpegQuality
            | Self::MirrorFront
            | Self::MediaFolder
            | Self::SeriesLength
            | Self::DenoisePhotoMode => ApplyMoment::NextShot,
            Self::Metering | Self::StartupPreset => ApplyMoment::NextLaunch,
            Self::Flicker
            | Self::EvStep
            | Self::EvRange
            | Self::LowLightPriority
            | Self::LowLightIsoThreshold
            | Self::LowLightMaxShutter
            | Self::WhiteOnReturn
            | Self::WhiteFollowSpeed
            | Self::WhiteButtonSide
            | Self::TimerSlots
            | Self::PreserveAspect
            | Self::PreserveRaw
            | Self::PreserveExposure
            | Self::Grid
            | Self::Level
            | Self::Haptics
            | Self::LensShading
            | Self::DenoisePolicy
            | Self::DenoiseAutoPreset
            | Self::DenoisePreviewMode
            | Self::DenoiseStrength
            | Self::DenoiseImageAlignment
            | Self::DenoiseHotPixels
            | Self::DenoiseTemporal
            | Self::DenoiseSpatial => ApplyMoment::Immediately,
        }
    }
}

/// Одно изменение настройки: пункт вместе с новым значением.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingChange {
    /// Формат фото.
    PhotoFormat(PhotoFormat),
    /// Режим DNG (нетронутый / очищенный).
    DngMode(DngModeSetting),
    /// Качество HEIF.
    HeifQuality(EncoderQuality),
    /// Зеркало фронталки.
    MirrorFront(FrontMirror),
    /// Защита от мерцания.
    Flicker(FlickerProtection),
    /// Шаг EV.
    EvStep(EvStep),
    /// Размах EV.
    EvRange(EvRange),
    /// Приоритет частоты кадров / выдержки в темноте.
    LowLightPriority(LowLightPrioritySetting),
    /// Порог ISO до снижения частоты кадров в темноте.
    LowLightIsoThreshold(LowLightIsoThreshold),
    /// Потолок авто-выдержки фото в темноте.
    LowLightMaxShutter(LowLightMaxShutter),
    /// Белое при возврате.
    WhiteOnReturn(WhiteOnReturn),
    /// Скорость слежения.
    WhiteFollowSpeed(WhiteFollowSpeed),
    /// Сторона кнопки белого.
    WhiteButtonSide(ThumbSide),
    /// Пресет при запуске.
    StartupPreset(StartupPreset),
    /// Слоты таймера (черновик: порядок проверяет владелец настроек).
    TimerSlots(TimerSlotsDraft),
    /// Сохранять aspect.
    PreserveAspect(Preserve),
    /// Сохранять RAW.
    PreserveRaw(Preserve),
    /// Сохранять EV.
    PreserveExposure(Preserve),
    /// Сетка.
    Grid(Aid),
    /// Уровень.
    Level(Aid),
    /// Вибро-отклик.
    Haptics(Haptics),
    /// Качество JPEG.
    JpegQuality(EncoderQuality),
    /// Коррекция виньетирования.
    LensShading(LensShadingSetting),
    /// Кто замеряет экспозицию.
    Metering(MeteringOwner),
    /// Папка снимков.
    MediaFolder(MediaFolder),
    /// Длина серии записи RAW.
    SeriesLength(SeriesLength),
    /// Политика шумодава (Auto / Manual).
    DenoisePolicy(DenoisePolicySetting),
    /// Пресет авто-политики шумодава.
    DenoiseAutoPreset(AutoDenoisePresetSetting),
    /// Режим шумодава превью и видео.
    DenoisePreviewMode(DenoiseModeSetting),
    /// Режим шумодава снимка.
    DenoisePhotoMode(DenoiseModeSetting),
    /// Общая сила шумодава (Light / Standard / Strong).
    DenoiseStrength(DenoiseStrengthSetting),
    /// Уточнение совмещения кадров по картинке.
    DenoiseImageAlignment(ImageAlignmentSetting),
    /// Ручной тумблер коррекции горячих пикселей.
    DenoiseHotPixels(DenoiseLayerToggle),
    /// Ручной тумблер временного слоя CR5.
    DenoiseTemporal(DenoiseLayerToggle),
    /// Ручной тумблер пространственного прохода.
    DenoiseSpatial(DenoiseLayerToggle),
}

impl SettingChange {
    /// Какой пункт меняется.
    pub const fn item(&self) -> SettingItem {
        match self {
            Self::PhotoFormat(_) => SettingItem::PhotoFormat,
            Self::DngMode(_) => SettingItem::DngMode,
            Self::HeifQuality(_) => SettingItem::HeifQuality,
            Self::MirrorFront(_) => SettingItem::MirrorFront,
            Self::Flicker(_) => SettingItem::Flicker,
            Self::EvStep(_) => SettingItem::EvStep,
            Self::EvRange(_) => SettingItem::EvRange,
            Self::LowLightPriority(_) => SettingItem::LowLightPriority,
            Self::LowLightIsoThreshold(_) => SettingItem::LowLightIsoThreshold,
            Self::LowLightMaxShutter(_) => SettingItem::LowLightMaxShutter,
            Self::WhiteOnReturn(_) => SettingItem::WhiteOnReturn,
            Self::WhiteFollowSpeed(_) => SettingItem::WhiteFollowSpeed,
            Self::WhiteButtonSide(_) => SettingItem::WhiteButtonSide,
            Self::StartupPreset(_) => SettingItem::StartupPreset,
            Self::TimerSlots(_) => SettingItem::TimerSlots,
            Self::PreserveAspect(_) => SettingItem::PreserveAspect,
            Self::PreserveRaw(_) => SettingItem::PreserveRaw,
            Self::PreserveExposure(_) => SettingItem::PreserveExposure,
            Self::Grid(_) => SettingItem::Grid,
            Self::Level(_) => SettingItem::Level,
            Self::Haptics(_) => SettingItem::Haptics,
            Self::JpegQuality(_) => SettingItem::JpegQuality,
            Self::LensShading(_) => SettingItem::LensShading,
            Self::Metering(_) => SettingItem::Metering,
            Self::MediaFolder(_) => SettingItem::MediaFolder,
            Self::SeriesLength(_) => SettingItem::SeriesLength,
            Self::DenoisePolicy(_) => SettingItem::DenoisePolicy,
            Self::DenoiseAutoPreset(_) => SettingItem::DenoiseAutoPreset,
            Self::DenoisePreviewMode(_) => SettingItem::DenoisePreviewMode,
            Self::DenoisePhotoMode(_) => SettingItem::DenoisePhotoMode,
            Self::DenoiseStrength(_) => SettingItem::DenoiseStrength,
            Self::DenoiseImageAlignment(_) => SettingItem::DenoiseImageAlignment,
            Self::DenoiseHotPixels(_) => SettingItem::DenoiseHotPixels,
            Self::DenoiseTemporal(_) => SettingItem::DenoiseTemporal,
            Self::DenoiseSpatial(_) => SettingItem::DenoiseSpatial,
        }
    }
}

/// Почему изменение отвергнуто.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RejectionReason {
    /// Слоты таймера не возрастают.
    #[error("слоты таймера должны строго возрастать (короткий < средний < длинный)")]
    TimerSlotsNotIncreasing,
}

/// Изменение отвергнуто: состояние настроек не тронуто.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("настройка {item:?} отвергнута: {reason}")]
pub struct SettingRejected {
    /// Какой пункт.
    pub item: SettingItem,
    /// Почему.
    pub reason: RejectionReason,
}
