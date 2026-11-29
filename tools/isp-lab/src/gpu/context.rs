//! Контекст GPU стенда: устройство без экрана (`DeviceProfile::Headless`) — окно рисует `eframe` своим OpenGL,
//! а ISP и стадии считают в нашем Vulkan (картинка уходит в окно через чтение на CPU, см. `gpu::compose`).

use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::error::GpuInitError;
use gpu_vulkan::validation::ValidationMode;

use crate::config::{LabConfig, ValidationChoice};

/// Подпись приложения в Vulkan (видна в инструментах отладки GPU).
const APP_LABEL: &str = "fasticamera-isp-lab";

/// Создаёт контекст GPU стенда по настройкам запуска.
pub fn create_context(config: &LabConfig) -> Result<GpuContext, GpuInitError> {
    let validation = match config.validation {
        ValidationChoice::Off => ValidationMode::Disabled,
        ValidationChoice::Full => ValidationMode::FULL,
    };
    let mut context_config = GpuContextConfig::new(DeviceProfile::Headless, validation);
    context_config.app_label = APP_LABEL.to_owned();
    context_config.submit_wait_timeout = config.gpu_wait;
    GpuContext::new(&context_config)
}
