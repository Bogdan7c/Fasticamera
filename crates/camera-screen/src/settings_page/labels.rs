//! Названия значений настроек: слово словаря → текст из конфига. Единственное место, где значение превращается
//! в строку для страницы, поэтому главная страница и подстраницы называют вариант одинаково.

use settings_contract::{
    AppSettings, AutoDenoisePresetSetting, BuiltinLook, DenoiseModeSetting, DenoisePolicySetting,
    DenoiseStrengthSetting, DngModeSetting, EvRange, EvStep, FlickerProtection, LensShadingSetting,
    LowLightIsoThreshold, LowLightMaxShutter, LowLightPrioritySetting, MediaFolder, MeteringOwner, MeteringPeriod,
    PhotoFormat, SeriesLength, ShadingStrength, StartupPreset, ThumbSide, WhiteFollowSpeed, WhiteOnReturn,
};

use super::text::{METERING_COUNT_PLACEHOLDER, SettingsPageText, ValueTexts};

pub(super) fn format_name(values: &ValueTexts, format: PhotoFormat) -> &str {
    match format {
        PhotoFormat::Heif => &values.format_heif,
        PhotoFormat::Jpeg => &values.format_jpeg,
    }
}

pub(super) fn dng_mode_name(values: &ValueTexts, dng: DngModeSetting) -> &str {
    match dng {
        DngModeSetting::Untouched => &values.dng_untouched,
        DngModeSetting::Cleaned => &values.dng_cleaned,
    }
}

pub(super) fn flicker_name(values: &ValueTexts, flicker: FlickerProtection) -> &str {
    match flicker {
        FlickerProtection::Off => &values.flicker_off,
        FlickerProtection::Mains50Hz => &values.flicker_50,
        FlickerProtection::Mains60Hz => &values.flicker_60,
    }
}

pub(super) fn ev_step_name(values: &ValueTexts, step: EvStep) -> &str {
    match step {
        EvStep::Third => &values.ev_step_third,
        EvStep::Half => &values.ev_step_half,
        EvStep::Whole => &values.ev_step_whole,
    }
}

pub(super) fn ev_range_name(values: &ValueTexts, range: EvRange) -> &str {
    match range {
        EvRange::TwoStops => &values.ev_range_two,
        EvRange::ThreeStops => &values.ev_range_three,
    }
}

pub(super) fn low_light_priority_name(values: &ValueTexts, priority: LowLightPrioritySetting) -> &str {
    match priority {
        LowLightPrioritySetting::FrameRateFirst => &values.low_light_keep_fps,
        LowLightPrioritySetting::ShutterFirst => &values.low_light_longer_shutter,
    }
}

pub(super) fn low_light_iso_threshold_name(values: &ValueTexts, threshold: LowLightIsoThreshold) -> &str {
    match threshold {
        LowLightIsoThreshold::Iso200 => &values.low_light_iso_200,
        LowLightIsoThreshold::Iso400 => &values.low_light_iso_400,
        LowLightIsoThreshold::Iso800 => &values.low_light_iso_800,
        LowLightIsoThreshold::Iso1600 => &values.low_light_iso_1600,
    }
}

pub(super) fn low_light_max_shutter_name(values: &ValueTexts, limit: LowLightMaxShutter) -> &str {
    match limit {
        LowLightMaxShutter::Fps30 => &values.low_light_shutter_30,
        LowLightMaxShutter::Fps20 => &values.low_light_shutter_20,
        LowLightMaxShutter::Fps15 => &values.low_light_shutter_15,
        LowLightMaxShutter::Fps10 => &values.low_light_shutter_10,
        LowLightMaxShutter::Fps5 => &values.low_light_shutter_5,
    }
}

pub(super) fn on_return_name(values: &ValueTexts, rule: WhiteOnReturn) -> &str {
    match rule {
        WhiteOnReturn::TakeFromPhone => &values.on_return_take,
        WhiteOnReturn::KeepLast => &values.on_return_keep,
    }
}

pub(super) fn follow_speed_name(values: &ValueTexts, speed: WhiteFollowSpeed) -> &str {
    match speed {
        WhiteFollowSpeed::Ms100 => &values.follow_100,
        WhiteFollowSpeed::Ms300 => &values.follow_300,
        WhiteFollowSpeed::Ms600 => &values.follow_600,
        WhiteFollowSpeed::Ms1000 => &values.follow_1000,
    }
}

pub(super) fn side_name(values: &ValueTexts, side: ThumbSide) -> &str {
    match side {
        ThumbSide::Right => &values.side_right,
        ThumbSide::Left => &values.side_left,
    }
}

pub(super) fn shading_name(values: &ValueTexts, shading: LensShadingSetting) -> &str {
    match shading {
        LensShadingSetting::Off => &values.shading_off,
        LensShadingSetting::On(ShadingStrength::Quarter) => &values.shading_quarter,
        LensShadingSetting::On(ShadingStrength::Half) => &values.shading_half,
        LensShadingSetting::On(ShadingStrength::ThreeQuarters) => &values.shading_three_quarters,
        LensShadingSetting::On(ShadingStrength::Full) => &values.shading_full,
    }
}

pub(super) fn metering_name(values: &ValueTexts, owner: MeteringOwner) -> &str {
    match owner {
        MeteringOwner::Ours => &values.metering_ours,
        MeteringOwner::Phone => &values.metering_phone,
    }
}

/// Частота замера текстом: «Every frame» при N = 1, иначе шаблон «Every N frames» с подставленным числом.
pub(super) fn metering_period_name(values: &ValueTexts, period: MeteringPeriod) -> String {
    if period.is_every_frame() {
        values.metering_every_frame.clone()
    } else {
        values
            .metering_every_n_frames
            .replace(METERING_COUNT_PLACEHOLDER, &period.every_n_frames().to_string())
    }
}

pub(super) fn series_length_name(values: &ValueTexts, length: SeriesLength) -> &str {
    match length {
        SeriesLength::OneSecond => &values.series_1,
        SeriesLength::ThreeSeconds => &values.series_3,
        SeriesLength::FiveSeconds => &values.series_5,
    }
}

pub(super) fn denoise_policy_name(values: &ValueTexts, policy: DenoisePolicySetting) -> &str {
    match policy {
        DenoisePolicySetting::Auto => &values.denoise_policy_auto,
        DenoisePolicySetting::Manual => &values.denoise_policy_manual,
    }
}

pub(super) fn denoise_auto_preset_name(values: &ValueTexts, preset: AutoDenoisePresetSetting) -> &str {
    match preset {
        AutoDenoisePresetSetting::Balanced => &values.denoise_preset_balanced,
        AutoDenoisePresetSetting::Quality => &values.denoise_preset_quality,
        AutoDenoisePresetSetting::Eco => &values.denoise_preset_eco,
    }
}

pub(super) fn denoise_mode_name(values: &ValueTexts, mode: DenoiseModeSetting) -> &str {
    match mode {
        DenoiseModeSetting::Off => &values.denoise_off,
        DenoiseModeSetting::ChromaOnly3x3 => &values.denoise_chroma_3x3,
        DenoiseModeSetting::Bilateral3x3 => &values.denoise_bilateral_3x3,
        DenoiseModeSetting::ChromaOnly5x5 => &values.denoise_chroma_5x5,
        DenoiseModeSetting::Bilateral5x5 => &values.denoise_bilateral_5x5,
    }
}

pub(super) fn denoise_strength_name(values: &ValueTexts, strength: DenoiseStrengthSetting) -> &str {
    match strength {
        DenoiseStrengthSetting::Light => &values.denoise_strength_light,
        DenoiseStrengthSetting::Standard => &values.denoise_strength_standard,
        DenoiseStrengthSetting::Strong => &values.denoise_strength_strong,
    }
}

/// Путь папки берётся из словаря (`relative_path`): это имя в файловой системе, а не текст интерфейса.
pub(super) fn folder_name(folder: MediaFolder) -> &'static str {
    folder.relative_path()
}

/// Сводка слотов таймера: «3 · 5 · 10 s».
pub(super) fn timer_summary(text: &SettingsPageText, settings: &AppSettings) -> String {
    let slots = settings.timer;
    let numbers = [slots.short(), slots.medium(), slots.long()]
        .map(|seconds| seconds.seconds().to_string())
        .join(&text.values.slots_separator);
    format!("{numbers} {}", text.values.seconds_unit)
}

/// Имя встроенного пресета на случай, когда фактов о виде ещё нет.
pub(super) fn builtin_look_name(values: &ValueTexts, look: BuiltinLook) -> &str {
    match look {
        BuiltinLook::Honest => &values.preset_honest,
        BuiltinLook::AsEye => &values.preset_as_eye,
    }
}

/// Имя пресета запуска для строки главной страницы; `entries` — пресеты из фактов о виде (имена настоящие).
pub(super) fn startup_preset_name(
    text: &SettingsPageText,
    preset: StartupPreset,
    entries: &[look_contract::PresetEntry],
) -> String {
    match preset {
        StartupPreset::LastUsed => text.values.preset_last_used.clone(),
        StartupPreset::Builtin(look) => entries
            .iter()
            .find(|entry| entry.id == look_contract::PresetId::Builtin(builtin_preset_of(look)))
            .map_or_else(
                || builtin_look_name(&text.values, look).to_owned(),
                |entry| entry.name.as_str().to_owned(),
            ),
        StartupPreset::User(key) => entries
            .iter()
            .find(|entry| entry.id == look_contract::PresetId::User(look_contract::UserPresetId(key.0)))
            .map_or_else(
                || text.values.preset_missing.clone(),
                |entry| entry.name.as_str().to_owned(),
            ),
    }
}

pub(super) fn builtin_preset_of(look: BuiltinLook) -> look_contract::BuiltinPreset {
    match look {
        BuiltinLook::Honest => look_contract::BuiltinPreset::Honest,
        BuiltinLook::AsEye => look_contract::BuiltinPreset::AsEye,
    }
}

/// Обратный перевод: встроенный пресет из фактов о виде → слово словаря настроек.
pub(super) fn builtin_look_of(preset: look_contract::BuiltinPreset) -> BuiltinLook {
    match preset {
        look_contract::BuiltinPreset::Honest => BuiltinLook::Honest,
        look_contract::BuiltinPreset::AsEye => BuiltinLook::AsEye,
    }
}
