//! Тесты переводов: каждое значение настроек даёт ожидаемое значение получателя, а переводы туда и обратно сходятся.

use std::time::Duration;

use super::*;
use settings_contract::{EncoderQuality, MediaFolder, ShadingStrength};

#[test]
fn flicker_choice_maps_to_the_engine_setting_and_to_the_config_pair() {
    assert_eq!(
        flicker_setting_of(FlickerProtection::Off),
        FlickerProtectionSetting::Off
    );
    assert_eq!(
        flicker_setting_of(FlickerProtection::Mains50Hz),
        FlickerProtectionSetting::Protect(MainsFrequency::Hz50)
    );
    assert_eq!(
        flicker_setting_of(FlickerProtection::Mains60Hz),
        FlickerProtectionSetting::Protect(MainsFrequency::Hz60)
    );
    // Пара «политика + частота» даёт тот же выбор, что и прямой перевод (так стартует наш AE).
    for flicker in [
        FlickerProtection::Off,
        FlickerProtection::Mains50Hz,
        FlickerProtection::Mains60Hz,
    ] {
        let (policy, mains) = flicker_policy_of(flicker, MainsFrequency::Hz50);
        assert_eq!(policy.setting_for(mains), flicker_setting_of(flicker), "{flicker:?}");
    }
    // «Выкл» оставляет частоту из конфига, а не подменяет её.
    assert_eq!(
        flicker_policy_of(FlickerProtection::Off, MainsFrequency::Hz60),
        (FlickerPolicy::NeverProtect, MainsFrequency::Hz60)
    );
}

#[test]
fn the_white_rule_and_the_follow_speed_round_trip_for_every_value() {
    for rule in [WhiteResumeRule::TakeFromSource, WhiteResumeRule::KeepLast] {
        assert_eq!(resume_rule_of(on_return_of(rule)), rule);
    }
    for speed in WhiteFollowSpeed::ALL {
        assert_eq!(
            follow_speed_of(speed).millis(),
            u64::from(speed.transition_ms()),
            "{speed:?}: ступень человека — это ровно столько мс переезда"
        );
    }
}

#[test]
fn metering_maps_ours_to_the_own_controller_and_phone_to_the_vendor_one() {
    assert_eq!(exposure_controller_of(MeteringOwner::Ours), ExposureControllerKind::Own);
    assert_eq!(
        exposure_controller_of(MeteringOwner::Phone),
        ExposureControllerKind::Vendor
    );
}

#[test]
fn lens_shading_reaches_the_render_config_the_plan_and_the_isp_control_consistently() {
    use isp_model::lens_shading::CorrectionStrength;
    let base = ViewfinderLensShadingConfig::default();
    let off = lens_shading_config_of(LensShadingSetting::Off, base);
    assert_eq!(off.mode, LensShadingMode::Disabled);
    assert_eq!(
        planned_lens_shading_of(LensShadingSetting::Off),
        PlannedLensShading::Disabled
    );
    assert_eq!(
        lens_shading_control_for(LensShadingSetting::Off),
        LensShadingControl::Disabled
    );

    for strength in [
        ShadingStrength::Quarter,
        ShadingStrength::Half,
        ShadingStrength::ThreeQuarters,
        ShadingStrength::Full,
    ] {
        let setting = LensShadingSetting::On(strength);
        let config = lens_shading_config_of(setting, base);
        assert_eq!(config.mode, LensShadingMode::Enabled);
        let expected = f64::from(strength.fraction());
        assert!(
            (f64::from(config.strength.value()) - expected).abs() < 1e-6,
            "{strength:?}"
        );
        assert_eq!(
            config.control(),
            LensShadingControl::Enabled(CorrectionStrength::new(expected).expect("0…1")),
            "{strength:?}: виды конфига и команды совпадают"
        );
        // Видоискатель и снимок читают одно решение: план из конфига равен плану из настройки.
        assert_eq!(config.planned(), planned_lens_shading_of(setting), "{strength:?}");
    }
}

#[test]
fn still_plan_settings_follow_every_field_of_the_settings() {
    use still_contract::denoise::{DngOutputMode, StillDenoiseAlignment, StillDenoiseMode};

    let mut settings = AppSettings::default();
    settings.photo.heif_quality = EncoderQuality::try_from(80).expect("в диапазоне");
    settings.advanced.jpeg_quality = EncoderQuality::try_from(60).expect("в диапазоне");
    settings.photo.mirror_front = FrontMirror::LikePreview;
    settings.photo.dng_mode = DngModeSetting::Cleaned;
    settings.advanced.lens_shading = LensShadingSetting::Off;
    settings.denoise.photo_mode = DenoiseModeSetting::ChromaOnly5x5;
    settings.denoise.preview_mode = DenoiseModeSetting::Off;
    settings.denoise.image_alignment = ImageAlignmentSetting::Off;
    let plan = still_plan_settings_of(&settings);
    assert_eq!((plan.quality.heif.get(), plan.quality.jpeg.get()), (80, 60));
    assert_eq!(plan.mirror, StillMirror::FrontLikePreview);
    assert_eq!(plan.lens_shading, PlannedLensShading::Disabled);
    assert_eq!(plan.dng_mode, DngOutputMode::Cleaned);
    assert_eq!(plan.denoise.mode, StillDenoiseMode::ChromaOnlyHalfRes);
    assert_eq!(plan.denoise.alignment, StillDenoiseAlignment::GyroOnly);
    assert_eq!(plan.media_folder.as_str(), "DCIM/Camera");
}

#[test]
fn every_media_folder_of_the_settings_is_accepted_by_the_plan_without_the_fallback() {
    for folder in [
        MediaFolder::DcimCamera,
        MediaFolder::DcimFasticamera,
        MediaFolder::PicturesFasticamera,
    ] {
        let mut settings = AppSettings::default();
        settings.advanced.media_folder = folder;
        assert_eq!(
            still_plan_settings_of(&settings).media_folder.as_str(),
            folder.relative_path(),
            "{folder:?}"
        );
    }
}

#[test]
fn default_settings_equal_the_todays_behaviour_of_the_plan() {
    let plan = still_plan_settings_of(&AppSettings::default());
    assert_eq!(plan, StillPlanSettings::default());
}

#[test]
fn low_light_priority_maps_priority_and_iso_threshold() {
    for (threshold, iso) in [
        (LowLightIsoThreshold::Iso200, 200),
        (LowLightIsoThreshold::Iso400, 400),
        (LowLightIsoThreshold::Iso800, 800),
        (LowLightIsoThreshold::Iso1600, 1_600),
    ] {
        assert_eq!(
            low_light_priority_of(LowLightPrioritySetting::FrameRateFirst, threshold),
            LowLightPriority::FrameRateFirst { iso_threshold: iso }
        );
        assert_eq!(
            low_light_priority_of(LowLightPrioritySetting::ShutterFirst, threshold),
            LowLightPriority::ShutterFirst
        );
    }
}

#[test]
fn low_light_max_shutter_maps_every_step_to_expected_duration() {
    for (limit, ms) in [
        (LowLightMaxShutter::Fps30, 33),
        (LowLightMaxShutter::Fps20, 50),
        (LowLightMaxShutter::Fps15, 67),
        (LowLightMaxShutter::Fps10, 100),
        (LowLightMaxShutter::Fps5, 200),
    ] {
        assert_eq!(photo_auto_max_shutter_of(limit).duration(), Duration::from_millis(ms));
    }
}

#[test]
fn denoise_settings_map_total_to_render_loop_and_still_vocabularies() {
    use render_loop::config::{ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
    use settings_contract::{DenoiseModeSetting, DenoiseSettings, ImageAlignmentSetting};
    use still_contract::denoise::StillDenoiseMode;

    for (setting, vf_mode, still_mode) in [
        (
            DenoiseModeSetting::Off,
            ViewfinderDenoiseMode::Off,
            StillDenoiseMode::Off,
        ),
        (
            DenoiseModeSetting::ChromaOnly3x3,
            ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
            StillDenoiseMode::ChromaOnlyHalfRes3x3,
        ),
        (
            DenoiseModeSetting::Bilateral3x3,
            ViewfinderDenoiseMode::Bilateral3x3,
            StillDenoiseMode::Bilateral3x3,
        ),
        (
            DenoiseModeSetting::ChromaOnly5x5,
            ViewfinderDenoiseMode::ChromaOnlyHalfRes,
            StillDenoiseMode::ChromaOnlyHalfRes,
        ),
        (
            DenoiseModeSetting::Bilateral5x5,
            ViewfinderDenoiseMode::Bilateral5x5,
            StillDenoiseMode::Bilateral5x5,
        ),
    ] {
        assert_eq!(denoise_mode_of(setting), vf_mode);
        assert_eq!(still_denoise_mode_of(setting), still_mode);
    }
    assert_eq!(
        denoise_alignment_of(ImageAlignmentSetting::On),
        ViewfinderDenoiseAlignment::GyroAndImage
    );
    assert_eq!(
        denoise_alignment_of(ImageAlignmentSetting::Off),
        ViewfinderDenoiseAlignment::GyroOnly
    );

    let default_cfg = denoise_config_of(DenoiseSettings::default());
    assert_eq!(default_cfg.mode, ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3);
    assert_eq!(default_cfg.alignment, ViewfinderDenoiseAlignment::GyroAndImage);
    assert_eq!(default_cfg.strength, render_loop::config::DenoiseStrength::Standard);
    assert_eq!(
        default_cfg.policy,
        render_loop::config::ViewfinderDenoisePolicy::Auto {
            preset: render_loop::config::AutoPolicyPreset::Balanced,
        }
    );

    let manual = DenoiseSettings {
        policy: settings_contract::DenoisePolicySetting::Manual,
        strength: settings_contract::DenoiseStrengthSetting::Strong,
        hot_pixels: settings_contract::DenoiseLayerToggle::Off,
        temporal: settings_contract::DenoiseLayerToggle::On,
        image_alignment: ImageAlignmentSetting::Off,
        spatial: settings_contract::DenoiseLayerToggle::Off,
        ..DenoiseSettings::default()
    };
    let manual_cfg = denoise_config_of(manual);
    assert_eq!(manual_cfg.strength, render_loop::config::DenoiseStrength::Strong);
    assert_eq!(
        manual_cfg.policy,
        render_loop::config::ViewfinderDenoisePolicy::Manual {
            layers: render_loop::config::ViewfinderDenoiseManualLayers {
                hot_pixels: render_loop::config::ViewfinderDenoiseLayerToggle::Off,
                temporal: render_loop::config::ViewfinderDenoiseLayerToggle::On,
                alignment: render_loop::config::ViewfinderDenoiseLayerToggle::Off,
                spatial: render_loop::config::ViewfinderDenoiseLayerToggle::Off,
            }
        }
    );
    let still_manual = still_denoise_plan_of(manual);
    assert_eq!(still_manual.policy, still_contract::denoise::StillDenoisePolicy::Manual);
    assert_eq!(
        still_manual.strength,
        still_contract::denoise::StillDenoiseStrength::Strong
    );
    assert_eq!(
        still_manual.hot_pixels,
        still_contract::denoise::StillDenoiseLayerToggle::Off
    );
    assert_eq!(
        still_manual.temporal,
        still_contract::denoise::StillDenoiseLayerToggle::On
    );
    assert_eq!(
        still_manual.spatial,
        still_contract::denoise::StillDenoiseLayerToggle::Off
    );
}
