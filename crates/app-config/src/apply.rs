//! Применение одного изменения к значениям настроек (чистая функция, без ввода-вывода).

use settings_contract::{AppSettings, RejectionReason, SettingChange, SettingRejected, TimerSlots};

/// Изменилось ли что-то после применения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyEffect {
    /// Значение стало другим.
    Changed,
    /// Значение уже было таким.
    Unchanged,
}

/// Записывает значение в поле и говорит, изменилось ли оно.
fn assign<T: PartialEq>(slot: &mut T, value: T) -> ApplyEffect {
    if *slot == value {
        ApplyEffect::Unchanged
    } else {
        *slot = value;
        ApplyEffect::Changed
    }
}

/// Применяет изменение. Отвергнутое изменение настройки не трогает.
pub(crate) fn apply_change(settings: &mut AppSettings, change: SettingChange) -> Result<ApplyEffect, SettingRejected> {
    Ok(match change {
        SettingChange::PhotoFormat(value) => assign(&mut settings.photo.format, value),
        SettingChange::DngMode(value) => assign(&mut settings.photo.dng_mode, value),
        SettingChange::HeifQuality(value) => assign(&mut settings.photo.heif_quality, value),
        SettingChange::MirrorFront(value) => assign(&mut settings.photo.mirror_front, value),
        SettingChange::Flicker(value) => assign(&mut settings.exposure.flicker, value),
        SettingChange::EvStep(value) => assign(&mut settings.exposure.ev_step, value),
        SettingChange::EvRange(value) => assign(&mut settings.exposure.ev_range, value),
        SettingChange::LowLightPriority(value) => assign(&mut settings.exposure.low_light_priority, value),
        SettingChange::LowLightIsoThreshold(value) => assign(&mut settings.exposure.low_light_iso_threshold, value),
        SettingChange::LowLightMaxShutter(value) => assign(&mut settings.exposure.low_light_max_shutter, value),
        SettingChange::WhiteOnReturn(value) => assign(&mut settings.white.on_return, value),
        SettingChange::WhiteFollowSpeed(value) => assign(&mut settings.white.follow_speed, value),
        SettingChange::WhiteButtonSide(value) => assign(&mut settings.white.button_side, value),
        SettingChange::StartupPreset(value) => assign(&mut settings.look.startup, value),
        SettingChange::TimerSlots(draft) => {
            let slots = TimerSlots::try_from(draft).map_err(|_| SettingRejected {
                item: change.item(),
                reason: RejectionReason::TimerSlotsNotIncreasing,
            })?;
            assign(&mut settings.timer, slots)
        }
        SettingChange::PreserveAspect(value) => assign(&mut settings.preserve.aspect, value),
        SettingChange::PreserveRaw(value) => assign(&mut settings.preserve.raw, value),
        SettingChange::PreserveExposure(value) => assign(&mut settings.preserve.exposure, value),
        SettingChange::Grid(value) => assign(&mut settings.aids.grid, value),
        SettingChange::Level(value) => assign(&mut settings.aids.level, value),
        SettingChange::Haptics(value) => assign(&mut settings.feedback.haptics, value),
        SettingChange::JpegQuality(value) => assign(&mut settings.advanced.jpeg_quality, value),
        SettingChange::LensShading(value) => assign(&mut settings.advanced.lens_shading, value),
        SettingChange::Metering(value) => assign(&mut settings.advanced.metering, value),
        SettingChange::MediaFolder(value) => assign(&mut settings.advanced.media_folder, value),
        SettingChange::SeriesLength(value) => assign(&mut settings.recorder.series_length, value),
        SettingChange::DenoisePolicy(value) => assign(&mut settings.denoise.policy, value),
        SettingChange::DenoiseAutoPreset(value) => assign(&mut settings.denoise.auto_preset, value),
        SettingChange::DenoisePreviewMode(value) => assign(&mut settings.denoise.preview_mode, value),
        SettingChange::DenoisePhotoMode(value) => assign(&mut settings.denoise.photo_mode, value),
        SettingChange::DenoiseStrength(value) => assign(&mut settings.denoise.strength, value),
        SettingChange::DenoiseImageAlignment(value) => assign(&mut settings.denoise.image_alignment, value),
        SettingChange::DenoiseHotPixels(value) => assign(&mut settings.denoise.hot_pixels, value),
        SettingChange::DenoiseTemporal(value) => assign(&mut settings.denoise.temporal, value),
        SettingChange::DenoiseSpatial(value) => assign(&mut settings.denoise.spatial, value),
    })
}
