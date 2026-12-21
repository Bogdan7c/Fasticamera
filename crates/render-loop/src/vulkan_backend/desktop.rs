//! Конструкторы бэкенда показа для ПК (`sim-07`): одно семейство «где показывать на ПК».
//!
//! * без экрана (`VK_EXT_headless_surface`) — стенды и тесты потока рендера, режим агента настольной сборки;
//! * окно Wayland (`VK_KHR_wayland_surface`) — настольная сборка в настоящем окне (E153, FR113).
//!
//! Безэкранные конструкторы перенесены сюда из `vulkan_backend.rs` без изменений поведения, чтобы ПК-семейство
//! жило в одном месте рядом с новым окном (и чтобы центральный модуль бэкенда не перерос предел размера).
//! Путь кадра у всех один и тот же, что у телефона: опрос видоискателя, рисование, показ. Разница — только в
//! поверхности и в импорте кадров камеры (`make_importer`: на ПК нет `AHardwareBuffer`).
//!
//! Снимок экрана ([`VulkanDisplayBackend::screen_snapshot_port`]) есть у любого ПК-бэкенда: копия картинки показа
//! (E154). Поэтому снимок без окна и снимок окна получаются одним механизмом.

use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::error::GpuInitError;

use super::screen_snapshot::ScreenSnapshotPort;
use super::{CameraFeed, CameraImporterFactory, PresentationMode, VulkanBackendConfig, VulkanDisplayBackend};
use crate::viewfinder::WhiteLinks;

impl VulkanDisplayBackend {
    /// Конструктор СТЕНДА ПК: профиль `HeadlessPresentation` (swapchain на
    /// `VK_EXT_headless_surface`, без экрана и без display timing). Существует только для
    /// ПК-бенча и тестов потока рендера на настоящем драйвере; на телефоне не используется.
    pub fn new_headless_presentation(config: VulkanBackendConfig) -> Result<Self, GpuInitError> {
        Self::with_profile(
            config,
            DeviceProfile::HeadlessPresentation,
            PresentationMode::HeadlessBench,
        )
    }

    /// Конструктор СТЕНДА ПК с показом кадров камеры: импорт буферов — через `make_importer` (на ПК нет
    /// `AHardwareBuffer`, тест подставляет синтетические источники). Остальное — боевой путь:
    /// опрос видоискателя, сабмит с ожиданием/экспортом fence, учёт лизингов. `white_links` —
    /// как у боевого конструктора (тест публикует указания через писателя ящика).
    pub fn new_headless_camera_preview(
        config: VulkanBackendConfig,
        frames: raw_frame_stream::ViewfinderFrames,
        make_importer: CameraImporterFactory,
        white_links: WhiteLinks,
    ) -> Result<Self, GpuInitError> {
        let mut backend = Self::with_profile(
            config,
            DeviceProfile::HeadlessPresentation,
            PresentationMode::HeadlessBench,
        )?;
        backend.camera_feed = Some(CameraFeed::new(frames, make_importer));
        backend.white_links = white_links;
        Ok(backend)
    }

    /// Настольная сборка в настоящем окне Wayland (`sim-07`): профиль `WaylandPresentation`, окно (пара
    /// `wl_display` + `wl_surface` в `NativeSurface`) передаётся цели показа во владение, как окно Android.
    /// Импорт кадров камеры — через `make_importer`, как у стенда без экрана. Размер окна ведёт оболочка
    /// (`surfaceChanged`): Wayland его не диктует.
    pub fn new_wayland_camera_preview(
        config: VulkanBackendConfig,
        frames: raw_frame_stream::ViewfinderFrames,
        make_importer: CameraImporterFactory,
        white_links: WhiteLinks,
    ) -> Result<Self, GpuInitError> {
        let mut backend = Self::with_profile(
            config,
            DeviceProfile::WaylandPresentation,
            PresentationMode::WaylandWindow,
        )?;
        backend.camera_feed = Some(CameraFeed::new(frames, make_importer));
        backend.white_links = white_links;
        Ok(backend)
    }

    /// Порт снимка экрана этого бэкенда (E154): копия картинки первого кадра, показанного после запроса.
    /// Клонов сколько угодно; пережил бэкенд — ответ «бэкенд остановлен».
    pub fn screen_snapshot_port(&self) -> ScreenSnapshotPort {
        self.screen_snapshots.port()
    }
}
