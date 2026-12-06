//! Внешние профили, пресет и датчик движения для живого шумодава видоискателя (сессия `09`).
//!
//! Вынесены отдельно от `RenderLoopConfig`: JSON-конфиг не хранит тяжёлые таблицы калибровки
//! и пресет (`06-bilateral-default.json`), а композиция (`fasticamera-app`) или тест передают их
//! в [`crate::vulkan_backend::VulkanDisplayBackend`] перед присоединением surface.

use std::sync::Arc;

use camera_motion::DeviceMotionProfile;
use denoise_model::DenoisePolicyConfig;
use denoise_model::preset::DenoisePreset;
use noise_model::DeviceNoiseTable;
use shell_contract::motion::MotionSource;

/// Внешние зависимости живого шумодава видоискателя на потоке рендера.
#[derive(Clone)]
pub struct ViewfinderDenoiseRuntime {
    /// Прямой пресет ручек (`06-bilateral-default.json`).
    pub preset: Arc<DenoisePreset>,
    /// Пороги авто-политики шумодава (`viewfinder.denoise.policy_thresholds`).
    pub policy_config: DenoisePolicyConfig,
    /// Таблица шума устройства (`noise-profile.json`), если устройство известно.
    pub noise_table: Option<Arc<DeviceNoiseTable>>,
    /// Геометрия камер и поправка часов гироскопа (`camera-motion.json`), если устройство известно.
    pub motion_profile: Option<Arc<DeviceMotionProfile>>,
    /// Платформенный источник гироскопа (`None` в headless/тестах без датчика).
    pub motion_source: Option<Arc<dyn MotionSource>>,
}

impl Default for ViewfinderDenoiseRuntime {
    fn default() -> Self {
        Self {
            preset: Arc::new(DenoisePreset::default()),
            policy_config: DenoisePolicyConfig::default(),
            noise_table: None,
            motion_profile: None,
            motion_source: None,
        }
    }
}
