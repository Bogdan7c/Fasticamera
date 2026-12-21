//! Показ Android как часть платформы (sim-06): окно Android и импорт кадров `AHardwareBuffer` в Vulkan, разовые
//! проверки GPU на профиле Android.

use std::sync::Arc;

use gpu_vulkan::error::GpuInitError;
use gpu_vulkan::validation::ValidationMode;
use raw_frame_stream::ViewfinderFrames;
use render_loop::viewfinder::WhiteLinks;
use render_loop::vulkan_backend::{VulkanBackendConfig, VulkanDisplayBackend};

use crate::app_assembly::{DisplayPlatform, GpuDiagnosticsParts};
use crate::gpu_services::GpuDiagnostics;
use crate::vulkan_diagnostics::VulkanGpuDiagnostics;

/// Показ на окне Android.
pub(super) struct AndroidDisplayPlatform;

impl DisplayPlatform for AndroidDisplayPlatform {
    fn open_camera_preview(
        &self,
        config: VulkanBackendConfig,
        frames: ViewfinderFrames,
        white: WhiteLinks,
    ) -> Result<VulkanDisplayBackend, GpuInitError> {
        VulkanDisplayBackend::new_android_camera_preview(config, frames, white)
    }

    fn gpu_diagnostics(&self, validation: ValidationMode) -> GpuDiagnosticsParts {
        // Один объект под двумя ролями: его долгоживущий контекст GPU берёт и стенд насыщения (16a).
        let diagnostics = Arc::new(VulkanGpuDiagnostics::new(validation));
        GpuDiagnosticsParts {
            checks: Arc::clone(&diagnostics) as Arc<dyn GpuDiagnostics>,
            saturation: diagnostics,
        }
    }
}
