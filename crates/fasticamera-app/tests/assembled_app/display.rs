//! Показ ПК-платформы: настоящий Vulkan-бэкенд (RADV) на безэкранной поверхности и подставной импорт кадров.
//!
//! Конфиг бэкенда приходит от сборки (из конфига приложения). Здесь ему добавляются только «стендовые» поправки
//! рендера на общей видеокарте ПК, те же, что у стендов render-loop (`stand_backend_config`): длинные ожидания GPU
//! и заготовка вариантов ISP на потоке рендера. Продуктовые «телефонные» бюджеты ожидания на ПК с десятком
//! параллельных процессов дают ложные пропуски кадров.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use fasticamera::app_assembly::{DisplayPlatform, GpuDiagnosticsParts};
use fasticamera::gpu_services::UnavailableDiagnostics;
use fasticamera::saturation_bench::services::UnavailableSaturationGpu;
use gpu_vulkan::error::GpuInitError;
use gpu_vulkan::validation::ValidationMode;
use isp_vulkan::viewfinder::VariantPrewarm;
use raw_frame_stream::ViewfinderFrames;
use render_loop::viewfinder::WhiteLinks;
use render_loop::vulkan_backend::{CameraImporterFactory, VulkanBackendConfig, VulkanDisplayBackend};

use super::calls::{CallLog, names};
use super::scene::WallImporter;

/// Сколько ждём GPU в `acquire` кадра и при освобождении цепочки на общей видеокарте ПК.
const STAND_GPU_WAIT_BUDGET: Duration = Duration::from_secs(10);

/// Что тест знает о показе после того, как платформа ушла в сборку.
#[derive(Clone, Default)]
pub struct DisplayProbe {
    opened: Arc<AtomicU64>,
    gpu_failure: Arc<Mutex<Option<String>>>,
}

impl DisplayProbe {
    /// Сколько раз сборка просила поднять бэкенд показа.
    pub fn opens_requested(&self) -> u64 {
        self.opened.load(Ordering::Acquire)
    }

    /// Почему GPU не поднялся (`None` — поднялся или ещё не просили).
    pub fn gpu_failure(&self) -> Option<String> {
        self.gpu_failure.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Показ на безэкранной поверхности.
pub struct PcDisplayPlatform {
    pub probe: DisplayProbe,
    pub calls: CallLog,
}

impl DisplayPlatform for PcDisplayPlatform {
    fn open_camera_preview(
        &self,
        mut config: VulkanBackendConfig,
        frames: ViewfinderFrames,
        white: WhiteLinks,
    ) -> Result<VulkanDisplayBackend, GpuInitError> {
        self.calls.note(names::DISPLAY_OPEN_CAMERA_PREVIEW);
        self.probe.opened.fetch_add(1, Ordering::AcqRel);
        config.viewfinder.isp.variant_prewarm = VariantPrewarm::OnRenderThread;
        config.acquire_timeout = STAND_GPU_WAIT_BUDGET;
        config.teardown_timeout = STAND_GPU_WAIT_BUDGET;
        let make_importer: CameraImporterFactory = Box::new(|context| Ok(Box::new(WallImporter::new(context)?)));
        let opened = VulkanDisplayBackend::new_headless_camera_preview(config, frames, make_importer, white);
        if let Err(error) = &opened {
            // Отказ GPU — деградация приложения, а не ошибка сборки; тест по этой записи решает, пропустить ли себя.
            *self.probe.gpu_failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error.to_string());
        }
        opened
    }

    fn gpu_diagnostics(&self, _validation: ValidationMode) -> GpuDiagnosticsParts {
        self.calls.note(names::DISPLAY_GPU_DIAGNOSTICS);
        // Разовые проверки GPU и стенд насыщения на ПК не запускаются: у сценариев с ними свои стенды.
        const REASON: &str = "диагностика GPU не подключена к ПК-платформе теста";
        GpuDiagnosticsParts {
            checks: Arc::new(UnavailableDiagnostics::new(REASON)),
            saturation: Arc::new(UnavailableSaturationGpu::new(REASON)),
        }
    }
}
