//! Показ настольной сборки: тот же Vulkan-бэкенд, что на телефоне, на поверхности ПК (E153, E155).
//!
//! Где показывать, выбирает запуск ([`DesktopSurfaceKind`]): настоящее окно Wayland (его поверхность даёт
//! инструмент `tools/desktop`) или «без экрана» для агента и тестов. Путь кадра у обоих один: рендер рисует в
//! картинку swapchain и отдаёт её на показ — разница только в том, куда уходит картинка.
//!
//! Снимок экрана (E154) берётся у бэкенда: при открытии показа платформа кладёт его порт в общий слот, откуда
//! его читает управление настольной сборкой ([`super::control::DesktopControl::snapshot`]).
//!
//! Там же контекст видеокарты уходит в [`GpuContextSlot`]: по нему источник кадров получает буферы
//! ([`super::frame_memory`]). Камера стартует после открытия показа, поэтому к первому кадру слот заполнен.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError};

use fasticamera::app_assembly::{DisplayPlatform, GpuDiagnosticsParts};
use fasticamera::gpu_services::UnavailableDiagnostics;
use fasticamera::saturation_bench::services::UnavailableSaturationGpu;
use gpu_vulkan::error::GpuInitError;
use gpu_vulkan::swapchain::DisplayColorReport;
use gpu_vulkan::validation::ValidationMode;
use raw_frame_stream::ViewfinderFrames;
use render_loop::viewfinder::WhiteLinks;
use render_loop::viewfinder::white_replay::WhiteReplay;
use render_loop::vulkan_backend::{ScreenSnapshotPort, SharedFrameSumSink, VulkanBackendConfig, VulkanDisplayBackend};
use shell_contract::answer_schedule::SharedAnswerSchedule;
use shell_contract::material_start::MaterialStart;
use shell_contract::surface::PlatformWindow;

use super::camera::absent_camera_importer_factory;
use super::frame_memory::{FrameRegistry, GpuContextSlot, packed_raw_importer_factory};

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

/// Чем рендер читает кадры камеры.
#[derive(Clone)]
pub enum DesktopFrameImport {
    /// Камеры нет — кадров не будет.
    NoCamera,
    /// Кадры источника лежат в буферах видеокарты из этого реестра.
    Frames(FrameRegistry),
}

/// Показ платформы ПК.
pub struct DesktopDisplayPlatform {
    surface_kind: DesktopSurfaceKind,
    snapshots: SnapshotPortSlot,
    /// Сюда уходит контекст открытого показа или причина, по которой видеокарта не поднялась.
    gpu: GpuContextSlot,
    frames: DesktopFrameImport,
    /// Кому отдавать суммы кадров экрана и записи; `None` — их не считают.
    frame_sums: Option<SharedFrameSumSink>,
    /// Темп «как на телефоне» пошагового прогона; `None` — ответы видеокарты учитываются, как только готовы.
    answer_schedule: Option<SharedAnswerSchedule>,
    /// Повтор записанной сцены глазами белой; `None` — камера открыта вместе с приложением.
    white_replay: Option<WhiteReplay>,
    /// Начало материала записанной сцены; `None` — кадры идут не из записи.
    material_start: Option<MaterialStart>,
    /// Каким пространством рендер называет кадры экрана приложению.
    color_report: DisplayColorReport,
}

impl DesktopDisplayPlatform {
    /// Показ на поверхности `surface_kind`; порт снимка уйдёт в `snapshots`, контекст видеокарты — в `gpu`.
    pub fn new(
        surface_kind: DesktopSurfaceKind,
        snapshots: SnapshotPortSlot,
        gpu: GpuContextSlot,
        frames: DesktopFrameImport,
    ) -> Self {
        Self {
            surface_kind,
            snapshots,
            gpu,
            frames,
            frame_sums: None,
            answer_schedule: None,
            white_replay: None,
            material_start: None,
            color_report: DisplayColorReport::AsSurface,
        }
    }

    /// Считать суммы кадров и отдавать их `sink` (прогон, который будут сравнивать).
    #[must_use]
    pub fn with_frame_sums(mut self, sink: Option<SharedFrameSumSink>) -> Self {
        self.frame_sums = sink;
        self
    }

    /// Учитывать ответы видеокарты по расписанию `schedule` (прогон с темпом телефона).
    #[must_use]
    pub fn with_answer_schedule(mut self, schedule: Option<SharedAnswerSchedule>) -> Self {
        self.answer_schedule = schedule;
        self
    }

    /// Источник играет записанную сцену: белую продолжать (см. [`WhiteReplay`]).
    #[must_use]
    pub fn with_white_replay(mut self, replay: Option<WhiteReplay>) -> Self {
        self.white_replay = replay;
        self
    }

    /// Источник играет запись: память алгоритмов начинается заново на первом кадре материала (см. [`MaterialStart`]).
    #[must_use]
    pub fn with_material_start(mut self, start: Option<MaterialStart>) -> Self {
        self.material_start = start;
        self
    }

    /// Считать картинку экрана в названном пространстве (повтор сцены без окна).
    #[must_use]
    pub fn with_color_report(mut self, color_report: DisplayColorReport) -> Self {
        self.color_report = color_report;
        self
    }
}

impl DisplayPlatform for DesktopDisplayPlatform {
    fn open_camera_preview(
        &self,
        config: VulkanBackendConfig,
        frames: ViewfinderFrames,
        white: WhiteLinks,
    ) -> Result<VulkanDisplayBackend, GpuInitError> {
        let importer = match &self.frames {
            DesktopFrameImport::NoCamera => absent_camera_importer_factory(),
            DesktopFrameImport::Frames(registry) => packed_raw_importer_factory(registry.clone()),
        };
        let config = match &self.frame_sums {
            Some(sink) => config.with_frame_sums(Arc::clone(sink)),
            None => config,
        };
        let config = match &self.answer_schedule {
            Some(schedule) => config.with_answer_schedule(Arc::clone(schedule)),
            None => config,
        }
        .with_color_report(self.color_report);
        let config = match &self.white_replay {
            Some(replay) => config.with_white_replay(replay.clone()),
            None => config,
        };
        let config = match &self.material_start {
            Some(start) => config.with_material_start(start.clone()),
            None => config,
        };
        let opened = match self.surface_kind {
            DesktopSurfaceKind::WaylandWindow => {
                VulkanDisplayBackend::new_wayland_camera_preview(config, frames, importer, white)
            }
            DesktopSurfaceKind::Headless => {
                VulkanDisplayBackend::new_headless_camera_preview(config, frames, importer, white)
            }
        };
        match &opened {
            Ok(backend) => {
                self.snapshots.publish(backend.screen_snapshot_port());
                self.gpu.publish(backend.context().clone());
            }
            // Отказ видеокарты — деградация, а не ошибка сборки (как на телефоне); причина остаётся видна.
            Err(error) => self.gpu.fail(error.to_string()),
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
