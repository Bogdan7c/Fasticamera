//! Названия значений настроек: слово словаря → текст из конфига. Единственное место, где значение превращается
//! в строку для страницы, поэтому главная страница и подстраницы называют вариант одинаково.

use settings_contract::{
    AppSettings, BuiltinLook, EvRange, EvStep, FlickerProtection, LensShadingSetting, MediaFolder, MeteringOwner,
    PhotoFormat, SeriesLength, ShadingStrength, StartupPreset, ThumbSide, WhiteFollowSpeed, WhiteOnReturn,
};

use super::text::{SettingsPageText, ValueTexts};

pub(super) fn format_name(values: &ValueTexts, format: PhotoFormat) -> &str {
    match format {
        PhotoFormat::Heif => &values.format_heif,
        PhotoFormat::Jpeg => &values.format_jpeg,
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

pub(super) fn series_length_name(values: &ValueTexts, length: SeriesLength) -> &str {
    match length {
        SeriesLength::OneSecond => &values.series_1,
        SeriesLength::ThreeSeconds => &values.series_3,
        SeriesLength::FiveSeconds => &values.series_5,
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
