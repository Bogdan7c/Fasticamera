//! Вшитые профили шумодава видоискателя: тройка пресетов силы (`Light / Standard / Strong`),
//! таблица шума и профиль движения.
//!
//! Все пресеты и калибровки разбираются и проверяются строго при старте приложения ДО сверки устройства
//! (`device.make/model`): битый вшитый профиль — явная ошибка запуска ([`DenoiseProfileError`]). На чужом
//! телефоне таблица шума и профиль движения отбрасываются с записью в лог (остаётся банк пресетов +
//! запасной путь `PhoneProfile`), чтобы не применять калибровки OnePlus CPH2447 к другому сенсору и объективу.

use std::sync::Arc;

use camera_motion::{DeviceMotionProfile, MotionProfileError};
use denoise_model::{DenoisePresetBank, DenoisePresetBankError};
use noise_model::{DeviceIdentity, DeviceNoiseTable, TableParseError};
use render_loop::vulkan_backend::ViewfinderDenoiseRuntime;
use shell_contract::motion::MotionSource;

use crate::device_config::DeviceConfig;

/// Пресет силы `Light` (`DN124`).
const EMBEDDED_LIGHT_PRESET_JSON: &str = include_str!("../../../device-profiles/denoise/11-strength-light.json");
/// Пресет силы `Standard` (по умолчанию, `DN102` / `06-bilateral-default.json`).
const EMBEDDED_STANDARD_PRESET_JSON: &str = include_str!("../../../device-profiles/denoise/06-bilateral-default.json");
/// Пресет силы `Strong` (`DN124`).
const EMBEDDED_STRONG_PRESET_JSON: &str = include_str!("../../../device-profiles/denoise/11-strength-strong.json");
/// Калибровка шума OnePlus 11 (CPH2447).
const EMBEDDED_NOISE_TABLE_JSON: &str = include_str!("../../../device-profiles/oneplus-cph2447/noise-profile.json");
/// Профиль гироскопа и оптики OnePlus 11 (CPH2447).
const EMBEDDED_MOTION_PROFILE_JSON: &str = include_str!("../../../device-profiles/oneplus-cph2447/camera-motion.json");

const EXPECTED_MANUFACTURER: &str = "OnePlus";
const EXPECTED_MODEL: &str = "CPH2447";

/// Ошибка разбора вшитых профилей шумодава.
#[derive(Debug, thiserror::Error)]
pub enum DenoiseProfileError {
    /// Не разобран или не согласован банк пресетов силы `Light / Standard / Strong`.
    #[error("банк пресетов шумодава: {0}")]
    PresetBank(#[from] DenoisePresetBankError),
    /// Не разобрана таблица шума устройства.
    #[error("таблица шума шумодава: {0}")]
    NoiseTable(#[from] TableParseError),
    /// Не разобран профиль движения устройства.
    #[error("профиль движения шумодава: {0}")]
    MotionProfile(#[from] MotionProfileError),
}

/// Загруженные профили шумодава для устройства `device` и источника гироскопа `motion_source`.
pub fn embedded_denoise_runtime(
    device: &DeviceConfig,
    motion_source: Option<Arc<dyn MotionSource>>,
) -> Result<ViewfinderDenoiseRuntime, DenoiseProfileError> {
    parse_denoise_runtime(
        EMBEDDED_LIGHT_PRESET_JSON,
        EMBEDDED_STANDARD_PRESET_JSON,
        EMBEDDED_STRONG_PRESET_JSON,
        EMBEDDED_NOISE_TABLE_JSON,
        EMBEDDED_MOTION_PROFILE_JSON,
        device,
        motion_source,
    )
}

/// Разбирает все вшитые JSON и подбирает профили устройства `device`.
pub fn parse_denoise_runtime(
    light_json: &str,
    standard_json: &str,
    strong_json: &str,
    noise_json: &str,
    motion_json: &str,
    device: &DeviceConfig,
    motion_source: Option<Arc<dyn MotionSource>>,
) -> Result<ViewfinderDenoiseRuntime, DenoiseProfileError> {
    let presets = Arc::new(DenoisePresetBank::from_json(light_json, standard_json, strong_json)?);
    let expected = DeviceIdentity {
        manufacturer: EXPECTED_MANUFACTURER.to_owned(),
        model: EXPECTED_MODEL.to_owned(),
    };
    let noise_table = Arc::new(DeviceNoiseTable::parse(noise_json, &expected)?);
    let motion_profile = Arc::new(DeviceMotionProfile::parse(motion_json)?);

    if device_matches_cph2447(device) {
        Ok(ViewfinderDenoiseRuntime {
            presets,
            noise_table: Some(noise_table),
            motion_profile: Some(motion_profile),
            motion_source,
            policy_config: Default::default(),
            active_warp_slot: Default::default(),
        })
    } else {
        tracing::info!(
            target: "fasticamera::denoise_profiles",
            expected_manufacturer = EXPECTED_MANUFACTURER,
            expected_model = EXPECTED_MODEL,
            device_manufacturer = ?device.make,
            device_model = ?device.model,
            "профили шума и движения сняты на другом устройстве: используется запасной путь без таблицы OnePlus"
        );
        Ok(ViewfinderDenoiseRuntime {
            presets,
            noise_table: None,
            motion_profile: None,
            motion_source,
            policy_config: Default::default(),
            active_warp_slot: Default::default(),
        })
    }
}

/// Один вшитый профиль устройства как текст: имя для файла сцены и его JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedProfileText {
    /// Имя профиля в сцене (строчные латинские буквы, цифры и дефис).
    pub name: &'static str,
    pub json_text: &'static str,
}

/// Вшитые профили, которые приложение ПРИМЕНЯЕТ на устройстве `device`, — для снимка конфигурации сцены (сцену
/// воспроизводят с теми же профилями). Устройство чужое — список пуст: ни один профиль к нему не применяется.
pub fn embedded_profile_texts(device: &DeviceConfig) -> Vec<EmbeddedProfileText> {
    if !device_matches_cph2447(device) {
        return Vec::new();
    }
    vec![
        EmbeddedProfileText {
            name: "denoise-strength-light",
            json_text: EMBEDDED_LIGHT_PRESET_JSON,
        },
        EmbeddedProfileText {
            name: "denoise-strength-standard",
            json_text: EMBEDDED_STANDARD_PRESET_JSON,
        },
        EmbeddedProfileText {
            name: "denoise-strength-strong",
            json_text: EMBEDDED_STRONG_PRESET_JSON,
        },
        EmbeddedProfileText {
            name: "noise-profile",
            json_text: EMBEDDED_NOISE_TABLE_JSON,
        },
        EmbeddedProfileText {
            name: "camera-motion",
            json_text: EMBEDDED_MOTION_PROFILE_JSON,
        },
    ]
}

fn device_matches_cph2447(device: &DeviceConfig) -> bool {
    let (Some(make), Some(model)) = (device.make.as_deref(), device.model.as_deref()) else {
        return false;
    };
    EXPECTED_MANUFACTURER.eq_ignore_ascii_case(make.trim()) && EXPECTED_MODEL.eq_ignore_ascii_case(model.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oneplus_device() -> DeviceConfig {
        DeviceConfig {
            make: Some("oneplus".to_owned()),
            model: Some("CPH2447".to_owned()),
        }
    }

    #[test]
    fn embedded_profiles_parse_and_attach_on_cph2447() {
        use denoise_model::DenoiseStrength;
        use denoise_model::preset::DenoisePreset;

        let runtime = embedded_denoise_runtime(&oneplus_device(), None).expect("вшитые профили валидны");
        assert!(runtime.noise_table.is_some());
        assert!(runtime.motion_profile.is_some());
        let standard = runtime.presets.preset(DenoiseStrength::Standard);
        assert_eq!(standard, &DenoisePreset::default());
        assert!(standard.hot_pixels_enabled);
        assert!(standard.temporal_enabled);
        assert_ne!(runtime.presets.preset(DenoiseStrength::Light), standard);
        assert_ne!(runtime.presets.preset(DenoiseStrength::Strong), standard);
    }

    #[test]
    fn foreign_or_unknown_device_gets_none_for_device_profiles_without_error() {
        let foreign = DeviceConfig {
            make: Some("Google".to_owned()),
            model: Some("Pixel 9".to_owned()),
        };
        let rt_foreign = embedded_denoise_runtime(&foreign, None).expect("чужое устройство не ошибка");
        assert!(rt_foreign.noise_table.is_none());
        assert!(rt_foreign.motion_profile.is_none());

        let unknown = DeviceConfig::default();
        let rt_unknown = embedded_denoise_runtime(&unknown, None).expect("неизвестное устройство не ошибка");
        assert!(rt_unknown.noise_table.is_none());
        assert!(rt_unknown.motion_profile.is_none());
    }

    #[test]
    fn malformed_embedded_json_fails_even_for_unknown_device() {
        for (light, standard, strong, expected_strength) in [
            (
                "{bad",
                EMBEDDED_STANDARD_PRESET_JSON,
                EMBEDDED_STRONG_PRESET_JSON,
                denoise_model::DenoiseStrength::Light,
            ),
            (
                EMBEDDED_LIGHT_PRESET_JSON,
                "{bad",
                EMBEDDED_STRONG_PRESET_JSON,
                denoise_model::DenoiseStrength::Standard,
            ),
            (
                EMBEDDED_LIGHT_PRESET_JSON,
                EMBEDDED_STANDARD_PRESET_JSON,
                "{bad",
                denoise_model::DenoiseStrength::Strong,
            ),
        ] {
            let err = parse_denoise_runtime(
                light,
                standard,
                strong,
                EMBEDDED_NOISE_TABLE_JSON,
                EMBEDDED_MOTION_PROFILE_JSON,
                &DeviceConfig::default(),
                None,
            )
            .err()
            .expect("битый пресет должен падать");
            assert!(
                matches!(
                    err,
                    DenoiseProfileError::PresetBank(DenoisePresetBankError::Preset { strength, .. })
                        if strength == expected_strength
                ),
                "{err:?}"
            );
        }

        let err_motion = parse_denoise_runtime(
            EMBEDDED_LIGHT_PRESET_JSON,
            EMBEDDED_STANDARD_PRESET_JSON,
            EMBEDDED_STRONG_PRESET_JSON,
            EMBEDDED_NOISE_TABLE_JSON,
            "{}",
            &DeviceConfig::default(),
            None,
        )
        .err()
        .expect("битый профиль движения должен падать");
        assert!(
            matches!(err_motion, DenoiseProfileError::MotionProfile(_)),
            "{err_motion:?}"
        );
    }
}
