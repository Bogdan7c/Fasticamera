//! Показ настольной сборки: тот же Vulkan-бэкенд, что на телефоне, на поверхности ПК (E153, E155).
//!
//! Где показывать, выбирает запуск ([`DesktopSurfaceKind`]): настоящее окно Wayland (его поверхность даёт
//! инструмент `tools/desktop`) или «без экрана» для агента и тестов. Путь кадра у обоих один: рендер рисует в
//! картинку swapchain и отдаёт её на показ — разница только в том, куда уходит картинка.
//!
//! Снимок экрана (E154) берётся у бэкенда: при открытии показа платформа кладёт его порт в общий слот, откуда
//! его читает управление настольной сборкой ([`super::control::DesktopControl::snapshot`]).

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError};

use fasticamera::app_assembly::{DisplayPlatform, GpuDiagnosticsParts};
use fasticamera::gpu_services::UnavailableDiagnostics;
use fasticamera::saturation_bench::services::UnavailableSaturationGpu;
use gpu_vulkan::error::GpuInitError;
use gpu_vulkan::validation::ValidationMode;
use raw_frame_stream::ViewfinderFrames;
use render_loop::viewfinder::WhiteLinks;
use render_loop::vulkan_backend::{ScreenSnapshotPort, VulkanBackendConfig, VulkanDisplayBackend};
use shell_contract::surface::PlatformWindow;

use super::camera::absent_camera_importer_factory;

/// Почему разовых проверок видеокарты и стенда насыщения в настольной сборке нет: у них свои стенды на ПК.
const GPU_DIAGNOSTICS_ABSENT: &str = "диагностика GPU и стенд насыщения не подключены к настольной сборке";

/// Куда настольная сборка показывает экран телефона.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopSurfaceKind {
    /// Настоящее окно Wayland (`VK_KHR_wayland_surface`): поверхность приходит от инструмента окна.
    WaylandWindow,
    /// Без экрана (`VK_EXT_headless_surface`): агент и тесты смотрят экран снимком.
    Headless,
}

/// Общий слот порта снимка: платформа кладёт порт, когда сборка открывает показ; управление читает.
#[derive(Debug, Clone, Default)]
pub struct SnapshotPortSlot {
    port: Arc<Mutex<Option<ScreenSnapshotPort>>>,
}

impl SnapshotPortSlot {
    /// Порт снимка открытого показа; `None` — показ ещё не открыт или видеокарта не поднялась.
    pub fn port(&self) -> Option<ScreenSnapshotPort> {
        self.port.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn publish(&self, port: ScreenSnapshotPort) {
        *self.port.lock().unwrap_or_else(PoisonError::into_inner) = Some(port);
    }
}

/// Показ платформы ПК.
pub struct DesktopDisplayPlatform {
    surface_kind: DesktopSurfaceKind,
    snapshots: SnapshotPortSlot,
    /// Причина, по которой видеокарта не поднялась (`None` — поднялась или ещё не просили).
    gpu_failure: Arc<Mutex<Option<String>>>,
}

impl DesktopDisplayPlatform {
    /// Показ на поверхности `surface_kind`; порт снимка уйдёт в `snapshots`.
    pub fn new(surface_kind: DesktopSurfaceKind, snapshots: SnapshotPortSlot) -> Self {
        Self {
            surface_kind,
            snapshots,
            gpu_failure: Arc::default(),
        }
    }

    /// Ручка «почему видеокарта не поднялась» — для запуска и тестов.
    pub fn gpu_failure_slot(&self) -> Arc<Mutex<Option<String>>> {
        Arc::clone(&self.gpu_failure)
    }
}

impl DisplayPlatform for DesktopDisplayPlatform {
    fn open_camera_preview(
        &self,
        config: VulkanBackendConfig,
        frames: ViewfinderFrames,
        white: WhiteLinks,
    ) -> Result<VulkanDisplayBackend, GpuInitError> {
        let importer = absent_camera_importer_factory();
        let opened = match self.surface_kind {
            DesktopSurfaceKind::WaylandWindow => {
                VulkanDisplayBackend::new_wayland_camera_preview(config, frames, importer, white)
            }
            DesktopSurfaceKind::Headless => {
                VulkanDisplayBackend::new_headless_camera_preview(config, frames, importer, white)
            }
        };
        match &opened {
            Ok(backend) => self.snapshots.publish(backend.screen_snapshot_port()),
            // Отказ видеокарты — деградация, а не ошибка сборки (как на телефоне); причина остаётся видна.
            Err(error) => {
                *self.gpu_failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error.to_string());
            }
        }
        opened
    }

    fn gpu_diagnostics(&self, _validation: ValidationMode) -> GpuDiagnosticsParts {
        GpuDiagnosticsParts {
            checks: Arc::new(UnavailableDiagnostics::new(GPU_DIAGNOSTICS_ABSENT)),
            saturation: Arc::new(UnavailableSaturationGpu::new(GPU_DIAGNOSTICS_ABSENT)),
        }
    }
}

/// Окно «без экрана»: бэкенд безэкранного показа не разыменовывает указатель окна (поверхность создаётся
/// расширением `VK_EXT_headless_surface` без окна), поэтому достаточно «висячего» указателя.
pub struct HeadlessWindow;

impl PlatformWindow for HeadlessWindow {
    fn raw_window(&self) -> NonNull<c_void> {
        NonNull::dangling()
    }
}
