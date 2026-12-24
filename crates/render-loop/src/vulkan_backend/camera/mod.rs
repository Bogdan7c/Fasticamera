//! Показ кадров камеры: видоискатель через ISP на GPU (сессия 07) или отладочная мозаика (сессия 05).
//!
//! # Кто чем владеет
//! * [`CameraSession`] (`session`) — состояние показа одной surface: учёт лизингов, серии сабмитов,
//!   экспортируемый семафор, импортёр, параметры ISP, привязка статистики AWB к кадрам. Единственный,
//!   кто решает, когда кадр можно вернуть камере;
//! * [`CameraPipelines`] (`pipelines`) — объекты GPU, записанные в кадры цели: ISP видоискателя,
//!   компоновщик, отладочная мозаика, метки времени кадра; запись команд кадра видоискателя;
//! * `white_balance` — белая на потоке рендера (white-balance 01): указание владельца, холодный старт, источники;
//! * `exposure` — наш AE на потоке рендера (сессия 08a): замер по общей статистике, предложения движку, остаточная подтяжка ISP;
//!   `statistics_schedule` — единственный владелец решения «считать ли статистику на кадре» (потребители заявляют потребность, сегодня — AE);
//! * `isp_params` — кэш `IspParams` (пересчёт только при смене входов); `placement` — где на экране
//!   изображение; `settings` — что меняют команды; `viewfinder_stats` — диагностика видоискателя;
//! * `headroom_bench` — стенд «запас под видео» (V4): нагрузка полного кадра над тем же RAW в том же
//!   сабмите, её ленивое создание и освобождение по завершённым сериям; `headroom_stats` — его счётчики;
//! * [`lease::LeaseLedger`] — правила «что и когда возвращать» (нейтральный, без Vulkan);
//! * [`submissions::SubmissionTracker`] — когда GPU точно закончил (нейтральный);
//! * [`CameraFrameImporter`] — шов импорта буфера камеры в Vulkan: на телефоне `AHardwareBuffer`
//!   без копий (`android_importer`), на ПК — синтетические источники теста;
//! * `ui_state` + `pipelines/ui_pass` — UI и стекло поверх видоискателя (сессия 11): источник кадра UI и счётчики
//!   живут в бэкенде (`UiOverlayState`), рендер UI — в `CameraPipelines` (создаётся лениво, только при источнике);
//! * `passport` — перевод паспорта кадра в параметры предпросмотра.
//!
//! # Инварианты
//! 1. Лизинг возвращается камере только вместе с fence сабмита, который уже не читает буфер
//!    (или после подтверждённого простоя GPU); никогда — «просто так».
//! 2. Кадр мозаики, который читал последний принятый сабмит, не возвращается: он может быть
//!    перерисован. Кадр ISP читается ровно одним сабмитом и возвращается с fence ЭТОГО сабмита —
//!    на экране дальше живёт изображение видоискателя, RAW больше не нужен.
//! 3. Выброшенный лизинг при зависшем GPU — намеренная учтённая утечка, а не возврат.

mod continuity;
mod denoise_runtime;
pub(in crate::vulkan_backend::camera) mod dual_cam;
mod export_recovery;
mod exposure;
pub(in crate::vulkan_backend::camera) mod external_stage;
mod flash_facts;
mod frame_role;
mod gpu_done_wake;
mod headroom_bench;
mod headroom_stats;
mod isp_failure_log;
mod isp_params;
mod isp_params_stops;
pub(in crate::vulkan_backend) mod journal;
mod lease;
mod look_ahead;
mod look_stops_publisher;
mod ownership;
mod passport;
mod pipelines;
mod placement;
mod reference_capture;
mod scene_boundary;
mod session;
mod settings;
mod statistics_schedule;
mod still;
mod submissions;
mod ui_state;
mod video_color_view;
#[cfg(not(target_os = "android"))]
mod video_encoder_ready;
mod video_encoder_sink;
pub(in crate::vulkan_backend) mod video_path;
mod video_probe;
pub(in crate::vulkan_backend::camera) mod video_stabilization;
mod video_still;
mod viewfinder_stats;
mod white_balance;

#[cfg(target_os = "android")]
mod android_importer;

use std::sync::Arc;

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
pub use gpu_vulkan::hardware_buffer_cache::SubmissionSerial;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use raw_frame_stream::{RawFrameLease, ViewfinderFrames};

pub use self::denoise_runtime::ViewfinderDenoiseRuntime;
pub(super) use self::exposure::AutoExposureParts;
pub(super) use self::exposure::ResidualGainLimits;
pub(super) use self::headroom_bench::HeadroomBenchParts;
pub(super) use self::headroom_stats::HeadroomLiveState;
pub(super) use self::pipelines::CameraPipelines;
pub(super) use self::session::{
    AcquiredFrame, CameraDrawError, CameraSession, CameraSessionFailure, CameraSessionParts, FrameDisposition,
};
pub(super) use self::settings::{ScopeWithdrawal, ViewfinderSettings};
pub(super) use self::still::{
    GpuMaker, PortStillClock, StillDiagnostics, StillEngine, StillFeed, VulkanStillGpu, VulkanStillSettings,
};
pub(super) use self::ui_state::{UiOverlayFrame, UiOverlayState};
pub(super) use self::video_encoder_sink::VulkanVideoEncoderSink;
#[cfg(feature = "test-support")]
pub use self::video_probe::VideoProbeSinkBackend;

/// Сколько полос синхронизации нужно цели кодера видеопути (по две на каждый слот шага видео): столько слотов
/// дескрипторов и семафоров acquire передаётся `VideoEncoderSurfaceTarget::attach` (и тестовым приёмникам).
/// Боевой код берёт число полос у `SlotPlan` сессии; константа нужна только тестовым стендам (`test-support`), поэтому
/// под Android без этой фичи её нет вовсе, а не «мёртвая».
#[cfg(feature = "test-support")]
pub const VIDEO_ENCODER_LANES: usize =
    self::video_path::step_ring::VIDEO_STEP_SLOTS * self::video_path::step_ring::ENCODER_LANES_PER_STEP;
pub(super) use self::viewfinder_stats::ViewfinderStats;
pub(super) use self::white_balance::WhiteBalanceParts;

#[cfg(target_os = "android")]
pub use self::android_importer::AndroidCameraImporter;

/// Не удалось подготовить буфер камеры к рисованию.
#[derive(Debug, thiserror::Error)]
pub enum CameraImportError {
    /// Ошибка GPU при импорте.
    #[error("ошибка GPU при импорте кадра камеры: {0}")]
    Gpu(#[from] GpuError),
    /// Раскладка буфера не согласуется с паспортом или размером аллокации — догадываться нельзя.
    #[error("раскладка буфера камеры не определена: {0}")]
    Layout(String),
    /// Прочая ошибка платформенного импорта (описание уже содержит причину).
    #[error("импорт буфера камеры: {0}")]
    Platform(String),
}

/// Шов импорта буфера камеры в GPU. Реализации: `AndroidCameraImporter` (телефон, без копий) и
/// тестовая на ПК. Объекты Vulkan, на которые ссылается [`MosaicSource`], принадлежат импортёру и
/// живут, пока он их не освободит (`retire_completed` / `release_all_imports_gpu_idle`).
pub trait CameraFrameImporter: Send {
    /// Импортирует буфер лизинга (или находит уже импортированный) для сабмита серии `submission`.
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError>;

    /// GPU закончил сабмиты до `completed` включительно: можно уничтожить ставшие ненужными импорты.
    fn retire_completed(&mut self, completed: SubmissionSerial);

    /// GPU подтверждённо простаивает: уничтожить ВСЕ импорты.
    fn release_all_imports_gpu_idle(&mut self);

    /// Сколько импортов сейчас живо.
    fn imports_alive(&self) -> usize;

    /// Счётчики кэша импортов (попадания и промахи).
    fn cache_counters(&self) -> ImportCacheCounters;
}

/// Фабрика импортёра: вызывается при каждом присоединении surface, получает контекст GPU бэкенда.
pub type CameraImporterFactory =
    Box<dyn Fn(&GpuContext) -> Result<Box<dyn CameraFrameImporter>, CameraImportError> + Send>;

/// Фабрика импортёра, общая для показа и снимков (сессия 14): снимок создаёт свой импортёр тем же способом, что
/// показ (серии сабмитов у импортёров независимы, жизнь импорта по серии не конфликтует с видоискателем).
#[derive(Clone)]
pub struct SharedImporterFactory(Arc<std::sync::Mutex<CameraImporterFactory>>);

impl SharedImporterFactory {
    /// Оборачивает фабрику для совместного использования.
    pub fn new(factory: CameraImporterFactory) -> Self {
        Self(Arc::new(std::sync::Mutex::new(factory)))
    }

    /// Создаёт новый импортёр для контекста `context`.
    pub fn make(&self, context: &GpuContext) -> Result<Box<dyn CameraFrameImporter>, CameraImportError> {
        let factory = self
            .0
            .lock()
            .map_err(|_| CameraImportError::Platform("фабрика импортёров отравлена паникой".to_owned()))?;
        (factory)(context)
    }
}

/// Откуда бэкенд берёт кадры камеры вместо тестового паттерна.
pub struct CameraFeed {
    /// Видоискатель потока кадров основной камеры (общий для всех присоединений surface).
    pub(super) frames: Arc<ViewfinderFrames>,
    /// Видоискатель второго потока кадров для `Dual-Cam` PiP (`None` вне `Dual-Cam`).
    pub(super) secondary_frames: Option<Arc<ViewfinderFrames>>,
    /// Создаёт импортёр под каждую surface (и для снимков).
    pub(super) make_importer: SharedImporterFactory,
    /// Взвод видеопути и `View Assist`: переживают пересоздание рисовальщика камеры.
    pub(super) video_memory: self::video_path::memory::VideoPathMemory,
    /// Пульт пробуждения потока рендера (появляется, когда поток его выдал): сессия камеры запускает по нему
    /// ожидатель завершений GPU.
    pub(super) render_wake: Option<crate::thread::RenderWake>,
}

impl CameraFeed {
    /// Хаб кадров (основной и второй для `Dual-Cam`) будит поток рендера по приходу кадра. Слушатель один на хаб и
    /// живёт, пока жив хаб; в PHOTO-режиме пробуждение гасит сам `RenderWake` (путь не взведён).
    pub(super) fn wake_render_thread_on_arrival(&mut self, wake: crate::thread::RenderWake) {
        self.render_wake = Some(wake.clone());
        let listener: Arc<dyn raw_frame_stream::FrameArrivalListener> = Arc::new(wake);
        self.frames.set_arrival_listener(Some(Arc::clone(&listener)));
        if let Some(secondary) = self.secondary_frames.as_ref() {
            secondary.set_arrival_listener(Some(listener));
        }
    }

    /// Кадры берутся из `frames`, импорт — реализацией, которую создаёт `make_importer`.
    pub fn new(frames: ViewfinderFrames, make_importer: CameraImporterFactory) -> Self {
        Self {
            frames: Arc::new(frames),
            secondary_frames: None,
            make_importer: SharedImporterFactory::new(make_importer),
            video_memory: self::video_path::memory::VideoPathMemory::default(),
            render_wake: None,
        }
    }

    /// Подключает поток кадров второй камеры (`Dual-Cam` PiP, сессия 09).
    pub fn with_secondary_frames(mut self, frames: ViewfinderFrames) -> Self {
        self.secondary_frames = Some(Arc::new(frames));
        self
    }
}
