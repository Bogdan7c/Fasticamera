//! Вшитые профили шумодава видоискателя: пресет `06-bilateral-default`, таблица шума и профиль движения.
//!
//! Все три JSON разбираются и проверяются строго при старте приложения ДО сверки устройства (`device.make/model`):
//! битый вшитый профиль — явная ошибка запуска ([`DenoiseProfileError`]). На чужом телефоне таблица шума и
//! профиль движения отбрасываются с записью в лог (остаётся пресет + запасной путь `PhoneProfile`), чтобы не
//! применять калибровки OnePlus CPH2447 к другому сенсору и объективу.

use std::sync::Arc;

use camera_motion::{DeviceMotionProfile, MotionProfileError};
use denoise_model::preset::{DenoisePreset, DenoisePresetError};
use noise_model::{DeviceIdentity, DeviceNoiseTable, TableParseError};
use render_loop::vulkan_backend::ViewfinderDenoiseRuntime;
use shell_contract::motion::MotionSource;

use crate::device_config::DeviceConfig;

/// Пресет продуктового шумодава по умолчанию (`DN102`).
const EMBEDDED_PRESET_JSON: &str = include_str!("../../../device-profiles/denoise/06-bilateral-default.json");
/// Калибровка шума OnePlus 11 (CPH2447).
const EMBEDDED_NOISE_TABLE_JSON: &str = include_str!("../../../device-profiles/oneplus-cph2447/noise-profile.json");
/// Профиль гироскопа и оптики OnePlus 11 (CPH2447).
const EMBEDDED_MOTION_PROFILE_JSON: &str = include_str!("../../../device-profiles/oneplus-cph2447/camera-motion.json");

const EXPECTED_MANUFACTURER: &str = "OnePlus";
const EXPECTED_MODEL: &str = "CPH2447";

/// Ошибка разбора вшитых профилей шумодава.
#[derive(Debug, thiserror::Error)]
pub enum DenoiseProfileError {
    /// Не разобран пресет `06-bilateral-default.json`.
    #[error("пресет шумодава: {0}")]
    Preset(#[from] DenoisePresetError),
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
        EMBEDDED_PRESET_JSON,
        EMBEDDED_NOISE_TABLE_JSON,
        EMBEDDED_MOTION_PROFILE_JSON,
        device,
        motion_source,
    )
}

/// Разбирает все три JSON и подбирает профили устройства `device`.
pub fn parse_denoise_runtime(
    preset_json: &str,
    noise_json: &str,
    motion_json: &str,
    device: &DeviceConfig,
    motion_source: Option<Arc<dyn MotionSource>>,
) -> Result<ViewfinderDenoiseRuntime, DenoiseProfileError> {
    let preset = Arc::new(DenoisePreset::from_json(preset_json)?);
    let expected = DeviceIdentity {
        manufacturer: EXPECTED_MANUFACTURER.to_owned(),
        model: EXPECTED_MODEL.to_owned(),
    };
    let noise_table = Arc::new(DeviceNoiseTable::parse(noise_json, &expected)?);
    let motion_profile = Arc::new(DeviceMotionProfile::parse(motion_json)?);

    if device_matches_cph2447(device) {
        Ok(ViewfinderDenoiseRuntime {
            preset,
            noise_table: Some(noise_table),
            motion_profile: Some(motion_profile),
            motion_source,
            policy_config: Default::default(),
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
            preset,
            noise_table: None,
            motion_profile: None,
            motion_source,
            policy_config: Default::default(),
        })
    }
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
        let runtime = embedded_denoise_runtime(&oneplus_device(), None).expect("вшитые профили валидны");
        assert!(runtime.noise_table.is_some());
        assert!(runtime.motion_profile.is_some());
        assert!(runtime.preset.hot_pixels_enabled);
        assert!(runtime.preset.temporal_enabled);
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
        let err = parse_denoise_runtime(
            "{bad",
            EMBEDDED_NOISE_TABLE_JSON,
            EMBEDDED_MOTION_PROFILE_JSON,
            &DeviceConfig::default(),
            None,
        )
        .err()
        .expect("битый пресет должен падать");
        assert!(matches!(err, DenoiseProfileError::Preset(_)), "{err:?}");

        let err_motion = parse_denoise_runtime(
            EMBEDDED_PRESET_JSON,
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
