//! Перевод значений настроек пользователя (`settings-contract`) в словари получателей: движка камеры, рендера и
//! плана снимка. Чистые функции без ввода-вывода: единственное место, где «что выбрал человек» превращается в
//! «что понимает получатель». Получатели друг о друге не знают, а словарь настроек не знает о них.
//!
//! Все переводы ТОТАЛЬНЫЕ: у каждого значения настроек есть значение получателя. Там, где тип получателя проверяет
//! диапазон (скорость слежения, сила коррекции, качество кодера), настройки уже гарантируют диапазон, поэтому
//! отказ проверки невозможен; на «невозможное» стоит запасное значение с громкой записью в журнал, а не паника.

use std::num::NonZeroU32;

use camera_contract::control::ExposureTime;
use camera_contract::three_a::{FlickerProtectionSetting, LowLightPriority, MainsFrequency, VideoAutoLowLightFps};
use camera_core::three_a_own::FlickerPolicy;
use camera_core::white::{WhiteFollowSpeed as EngineFollowSpeed, WhiteResumeRule};
use render_loop::config::{
    DenoisePolicyConfig, DenoiseStrength, LensShadingMode, ViewfinderDenoiseAlignment, ViewfinderDenoiseConfig,
    ViewfinderDenoiseLayerToggle, ViewfinderDenoiseManualLayers, ViewfinderDenoiseMode, ViewfinderDenoisePolicy,
    ViewfinderLensShadingConfig, lens_shading_control_of,
};
use render_loop::viewfinder::VideoViewAssistMode;
use settings_contract::{
    AppSettings, AutoDenoisePresetSetting, AutoLowLightFpsSetting, DenoiseLayerToggle, DenoiseModeSetting,
    DenoisePolicySetting, DenoiseSettings, DenoiseStrengthSetting, DngModeSetting, FlickerProtection, FrontMirror,
    ImageAlignmentSetting, LensShadingSetting, LowLightIsoThreshold, LowLightMaxShutter, LowLightPrioritySetting,
    MeteringOwner, MeteringPeriod, WhiteFollowSpeed, WhiteOnReturn,
};
use still_contract::denoise::{
    DngOutputMode, StillDenoiseAlignment, StillDenoiseLayerToggle, StillDenoiseMode, StillDenoisePlan,
    StillDenoisePolicy, StillDenoiseStrength,
};
use still_contract::lens_shading::{PlannedLensShading, PlannedShadingStrength};
use still_contract::media_path::MediaRelativePath;
use still_contract::mirror::StillMirror;
use still_contract::quality::{EncoderQuality as StillEncoderQuality, StillQuality};
use video_contract::{LowLightFpsFloor, VideoFps, ViewAssistMode};

use crate::auto_exposure_link::ExposureControllerKind;
use crate::still_plan_settings::StillPlanSettings;
use isp_model::lens_shading::LensShadingControl;

const LOG_TARGET: &str = "fasticamera::settings";

/// Защита от мерцания: «Выкл / 50 Гц / 60 Гц» человека → выбор движка.
pub fn flicker_setting_of(flicker: FlickerProtection) -> FlickerProtectionSetting {
    match flicker {
        FlickerProtection::Off => FlickerProtectionSetting::Off,
        FlickerProtection::Mains50Hz => FlickerProtectionSetting::Protect(MainsFrequency::Hz50),
        FlickerProtection::Mains60Hz => FlickerProtectionSetting::Protect(MainsFrequency::Hz60),
    }
}

/// Тот же выбор в паре «политика нашего AE + частота сети», в которой его хранят конфиги камеры. `Off` частоту
/// не несёт: остаётся та, что была (из конфига Android), чтобы позднее включение не сменило её молча.
pub fn flicker_policy_of(
    flicker: FlickerProtection,
    configured_mains: MainsFrequency,
) -> (FlickerPolicy, MainsFrequency) {
    match flicker_setting_of(flicker) {
        FlickerProtectionSetting::Off => (FlickerPolicy::NeverProtect, configured_mains),
        FlickerProtectionSetting::Protect(mains) => (FlickerPolicy::AlwaysProtect, mains),
    }
}

/// Приоритет темноты (фото-авто) и порог ISO → словарь движка.
pub fn low_light_priority_of(
    priority: LowLightPrioritySetting,
    iso_threshold: LowLightIsoThreshold,
) -> LowLightPriority {
    match priority {
        LowLightPrioritySetting::FrameRateFirst => LowLightPriority::FrameRateFirst {
            iso_threshold: iso_threshold.as_iso(),
        },
        LowLightPrioritySetting::ShutterFirst => LowLightPriority::ShutterFirst,
    }
}

/// Потолок авто-выдержки фото → `ExposureTime` для движка.
pub fn photo_auto_max_shutter_of(limit: LowLightMaxShutter) -> ExposureTime {
    let millis = std::num::NonZeroU64::new(u64::from(limit.duration_ms())).unwrap_or(std::num::NonZeroU64::MIN);
    ExposureTime::from_nonzero_millis(millis)
}

/// Правило возврата: выбор человека → правило движка.
pub fn resume_rule_of(on_return: WhiteOnReturn) -> WhiteResumeRule {
    match on_return {
        WhiteOnReturn::TakeFromPhone => WhiteResumeRule::TakeFromSource,
        WhiteOnReturn::KeepLast => WhiteResumeRule::KeepLast,
    }
}

/// Правило движка → выбор человека (перенос прежнего выбора из `white.json`).
pub fn on_return_of(rule: WhiteResumeRule) -> WhiteOnReturn {
    match rule {
        WhiteResumeRule::TakeFromSource => WhiteOnReturn::TakeFromPhone,
        WhiteResumeRule::KeepLast => WhiteOnReturn::KeepLast,
    }
}

/// Скорость слежения за белым: одна из четырёх ступеней человека → время переезда движка.
pub fn follow_speed_of(speed: WhiteFollowSpeed) -> EngineFollowSpeed {
    EngineFollowSpeed::from_millis(u64::from(speed.transition_ms())).unwrap_or_else(|error| {
        // Ступени 100…1000 мс, предел движка 10 000 мс: сюда попасть нельзя. Запасное — умолчание движка.
        tracing::error!(target: LOG_TARGET, %error, ?speed, "скорость слежения вне предела движка: взято умолчание");
        EngineFollowSpeed::DEFAULT
    })
}

/// Чья экспонометрия ведёт камеру: «наша» → наш AE, «телефона» → вендорский.
pub fn exposure_controller_of(metering: MeteringOwner) -> ExposureControllerKind {
    match metering {
        MeteringOwner::Ours => ExposureControllerKind::Own,
        MeteringOwner::Phone => ExposureControllerKind::Vendor,
    }
}

/// Частота замера человека («каждый N-й кадр», 1…15) → период статистики кадра рендера. Нуль словарь настроек не
/// допускает; запасное значение «каждый кадр» нужно только типу.
pub fn statistics_period_of(period: MeteringPeriod) -> NonZeroU32 {
    NonZeroU32::new(u32::from(period.every_n_frames())).unwrap_or(NonZeroU32::MIN)
}

/// Коррекция виньетирования человека → словарь плана снимка.
pub fn planned_lens_shading_of(setting: LensShadingSetting) -> PlannedLensShading {
    match setting {
        LensShadingSetting::Off => PlannedLensShading::Disabled,
        LensShadingSetting::On(strength) => {
            let planned = PlannedShadingStrength::new(f64::from(strength.fraction())).unwrap_or_else(|error| {
                // Доли 0,25…1,0 лежат в 0…1: сюда попасть нельзя. Запасное — полная коррекция (умолчание).
                tracing::error!(target: LOG_TARGET, %error, ?strength, "сила коррекции вне 0…1: взята полная");
                PlannedShadingStrength::FULL
            });
            PlannedLensShading::Enabled(planned)
        }
    }
}

/// Коррекция виньетирования человека → управление ISP видоискателя (команда `SetLensShading`).
pub fn lens_shading_control_for(setting: LensShadingSetting) -> LensShadingControl {
    lens_shading_control_of(planned_lens_shading_of(setting))
}

/// Секция рендера `viewfinder.lens_shading` с наложенным выбором человека: режим и сила берутся из настроек,
/// остальное (его нет) — как было. Так видоискатель стартует с выбором человека с первого кадра.
pub fn lens_shading_config_of(
    setting: LensShadingSetting,
    base: ViewfinderLensShadingConfig,
) -> ViewfinderLensShadingConfig {
    let control = lens_shading_control_for(setting);
    match control {
        LensShadingControl::Disabled => ViewfinderLensShadingConfig {
            mode: LensShadingMode::Disabled,
            ..base
        },
        LensShadingControl::Enabled(strength) => ViewfinderLensShadingConfig {
            mode: LensShadingMode::Enabled,
            strength,
        },
    }
}

/// Всё, что снимок берёт из настроек на момент нажатия: качество обоих кодеров, каталог, зеркало, виньетирование.
/// Формат (HEIF/JPEG) сюда НЕ входит: его выбирает экран по снимку настроек и кладёт в запрос снимка.
pub fn still_plan_settings_of(settings: &AppSettings) -> StillPlanSettings {
    let heif = still_quality_of(settings.photo.heif_quality.value());
    let jpeg = still_quality_of(settings.advanced.jpeg_quality.value());
    let folder = settings.advanced.media_folder.relative_path();
    let media_folder = MediaRelativePath::new(folder).unwrap_or_else(|error| {
        // Три каталога словаря настроек проверены тестом ниже; запасной — прежний `DCIM/Camera`.
        tracing::error!(target: LOG_TARGET, %error, folder, "каталог снимков не принят планом: взят DCIM/Camera");
        MediaRelativePath::default()
    });
    StillPlanSettings {
        quality: StillQuality { heif, jpeg },
        media_folder,
        mirror: match settings.photo.mirror_front {
            FrontMirror::AsSensor => StillMirror::AsSensor,
            FrontMirror::LikePreview => StillMirror::FrontLikePreview,
        },
        lens_shading: planned_lens_shading_of(settings.advanced.lens_shading),
        dng_mode: dng_mode_of(settings.photo.dng_mode),
        denoise: still_denoise_plan_of(settings.denoise),
    }
}

/// Режим DNG человека → словарь плана снимка.
pub fn dng_mode_of(mode: DngModeSetting) -> DngOutputMode {
    match mode {
        DngModeSetting::Untouched => DngOutputMode::Untouched,
        DngModeSetting::Cleaned => DngOutputMode::Cleaned,
    }
}

/// Режим шумодава человека → словарь плана снимка.
pub fn still_denoise_mode_of(mode: DenoiseModeSetting) -> StillDenoiseMode {
    match mode {
        DenoiseModeSetting::Off => StillDenoiseMode::Off,
        DenoiseModeSetting::ChromaOnly3x3 => StillDenoiseMode::ChromaOnlyHalfRes3x3,
        DenoiseModeSetting::Bilateral3x3 => StillDenoiseMode::Bilateral3x3,
        DenoiseModeSetting::ChromaOnly5x5 => StillDenoiseMode::ChromaOnlyHalfRes,
        DenoiseModeSetting::Bilateral5x5 => StillDenoiseMode::Bilateral5x5,
    }
}

/// Политика совмещения человека → словарь плана снимка.
pub fn still_denoise_alignment_of(alignment: ImageAlignmentSetting) -> StillDenoiseAlignment {
    match alignment {
        ImageAlignmentSetting::On => StillDenoiseAlignment::GyroAndImage,
        ImageAlignmentSetting::Off => StillDenoiseAlignment::GyroOnly,
    }
}

/// Переключатель политики снимка → словарь плана снимка.
pub const fn still_denoise_policy_of(policy: DenoisePolicySetting) -> StillDenoisePolicy {
    match policy {
        DenoisePolicySetting::Auto => StillDenoisePolicy::Auto,
        DenoisePolicySetting::Manual => StillDenoisePolicy::Manual,
    }
}

/// Тумблер слоя шумодава → словарь плана снимка.
pub const fn still_layer_toggle_of(toggle: DenoiseLayerToggle) -> StillDenoiseLayerToggle {
    match toggle {
        DenoiseLayerToggle::On => StillDenoiseLayerToggle::On,
        DenoiseLayerToggle::Off => StillDenoiseLayerToggle::Off,
    }
}

/// Сила шумодава человека → словарь плана снимка (`DN124`).
pub const fn still_denoise_strength_of(strength: DenoiseStrengthSetting) -> StillDenoiseStrength {
    match strength {
        DenoiseStrengthSetting::Light => StillDenoiseStrength::Light,
        DenoiseStrengthSetting::Standard => StillDenoiseStrength::Standard,
        DenoiseStrengthSetting::Strong => StillDenoiseStrength::Strong,
    }
}

/// Живые настройки шумодава → план снимка на момент нажатия (`runup_frames` решает конфиг рендера).
pub fn still_denoise_plan_of(settings: DenoiseSettings) -> StillDenoisePlan {
    StillDenoisePlan {
        mode: still_denoise_mode_of(settings.photo_mode),
        strength: still_denoise_strength_of(settings.strength),
        alignment: still_denoise_alignment_of(settings.image_alignment),
        policy: still_denoise_policy_of(settings.policy),
        hot_pixels: still_layer_toggle_of(settings.hot_pixels),
        temporal: still_layer_toggle_of(settings.temporal),
        spatial: still_layer_toggle_of(settings.spatial),
        runup_frames: None,
    }
}

/// Режим шумодава видоискателя человека → словарь рендера.
pub fn denoise_mode_of(mode: DenoiseModeSetting) -> ViewfinderDenoiseMode {
    match mode {
        DenoiseModeSetting::Off => ViewfinderDenoiseMode::Off,
        DenoiseModeSetting::ChromaOnly3x3 => ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
        DenoiseModeSetting::Bilateral3x3 => ViewfinderDenoiseMode::Bilateral3x3,
        DenoiseModeSetting::ChromaOnly5x5 => ViewfinderDenoiseMode::ChromaOnlyHalfRes,
        DenoiseModeSetting::Bilateral5x5 => ViewfinderDenoiseMode::Bilateral5x5,
    }
}

/// Политика совмещения по картинке → словарь рендера.
pub fn denoise_alignment_of(alignment: ImageAlignmentSetting) -> ViewfinderDenoiseAlignment {
    match alignment {
        ImageAlignmentSetting::On => ViewfinderDenoiseAlignment::GyroAndImage,
        ImageAlignmentSetting::Off => ViewfinderDenoiseAlignment::GyroOnly,
    }
}

const fn vf_layer_toggle_of(toggle: DenoiseLayerToggle) -> ViewfinderDenoiseLayerToggle {
    match toggle {
        DenoiseLayerToggle::On => ViewfinderDenoiseLayerToggle::On,
        DenoiseLayerToggle::Off => ViewfinderDenoiseLayerToggle::Off,
    }
}

/// Политика и ручные слои шумодава человека → словарь рендера.
pub const fn denoise_policy_of(settings: DenoiseSettings) -> ViewfinderDenoisePolicy {
    match settings.policy {
        DenoisePolicySetting::Auto => ViewfinderDenoisePolicy::Auto {
            preset: match settings.auto_preset {
                AutoDenoisePresetSetting::Balanced => render_loop::config::AutoPolicyPreset::Balanced,
                AutoDenoisePresetSetting::Quality => render_loop::config::AutoPolicyPreset::Quality,
                AutoDenoisePresetSetting::Eco => render_loop::config::AutoPolicyPreset::Eco,
            },
        },
        DenoisePolicySetting::Manual => ViewfinderDenoisePolicy::Manual {
            layers: ViewfinderDenoiseManualLayers {
                hot_pixels: vf_layer_toggle_of(settings.hot_pixels),
                temporal: vf_layer_toggle_of(settings.temporal),
                alignment: match settings.image_alignment {
                    ImageAlignmentSetting::On => ViewfinderDenoiseLayerToggle::On,
                    ImageAlignmentSetting::Off => ViewfinderDenoiseLayerToggle::Off,
                },
                spatial: vf_layer_toggle_of(settings.spatial),
            },
        },
    }
}

/// Сила шумодава человека → словарь рендера (`DN124`).
pub const fn denoise_strength_of(strength: DenoiseStrengthSetting) -> DenoiseStrength {
    match strength {
        DenoiseStrengthSetting::Light => DenoiseStrength::Light,
        DenoiseStrengthSetting::Standard => DenoiseStrength::Standard,
        DenoiseStrengthSetting::Strong => DenoiseStrength::Strong,
    }
}

/// Полная секция `viewfinder.denoise` из настроек пользователя.
pub fn denoise_config_of(settings: DenoiseSettings) -> ViewfinderDenoiseConfig {
    ViewfinderDenoiseConfig {
        mode: denoise_mode_of(settings.preview_mode),
        alignment: denoise_alignment_of(settings.image_alignment),
        policy: denoise_policy_of(settings),
        strength: denoise_strength_of(settings.strength),
        policy_thresholds: DenoisePolicyConfig::default(),
    }
}

/// Авто-снижение FPS в темноте при видеосъёмке (`AutoLowLightFpsSetting` × действующий `FPS`).
///
/// Нижнюю границу решает словарь видео ([`VideoFps::low_light_floor`]: `60 → 30`, `50 → 25`, `30 → 24`,
/// `24` — не снижать); здесь только перевод в команду движка.
pub const fn video_auto_low_light_fps_of(setting: AutoLowLightFpsSetting, fps: VideoFps) -> VideoAutoLowLightFps {
    match (setting, fps.low_light_floor()) {
        (AutoLowLightFpsSetting::Off, _) | (AutoLowLightFpsSetting::On, LowLightFpsFloor::NoDrop) => {
            VideoAutoLowLightFps::Off
        }
        (AutoLowLightFpsSetting::On, LowLightFpsFloor::DropTo { floor_fps }) => {
            VideoAutoLowLightFps::AllowDropTo { floor_fps }
        }
    }
}

/// Профиль предпросмотра LOG (`ViewAssistMode` → словарь рендера).
pub const fn video_view_assist_of(mode: ViewAssistMode) -> VideoViewAssistMode {
    match mode {
        ViewAssistMode::FlatLog => VideoViewAssistMode::FlatLog,
        ViewAssistMode::Rec709Preview => VideoViewAssistMode::Rec709Preview,
    }
}

/// Качество 1…100 словаря настроек → качество плана снимка (диапазоны совпадают).
fn still_quality_of(value: u8) -> StillEncoderQuality {
    StillEncoderQuality::try_from(value).unwrap_or_else(|error| {
        tracing::error!(target: LOG_TARGET, %error, "качество кодера вне 1…100: взято умолчание");
        StillEncoderQuality::DEFAULT
    })
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod tests;
