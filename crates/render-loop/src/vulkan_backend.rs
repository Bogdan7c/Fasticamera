//! Настоящий бэкенд показа поверх `gpu-vulkan`: `DisplayTarget` + тестовый паттерн.
//!
//! Архитектура (пакет C1, сессия 03):
//! * [`VulkanDisplayBackend`] реализует контракт [`DisplayBackend`]; поток рендера видит
//!   только этот трейт и нейтральные типы `backend`, а типы Vulkan переводятся здесь (`mapping`);
//! * `session::AttachedDisplay` владеет живым показом (цель, паттерн, окно ПК-стенда) и
//!   порядком уничтожения; бэкенд держит `Option` такого показа;
//! * `camera` — показ кадров камеры: видоискатель через ISP на GPU (сессия 07) или отладочная мозаика
//!   (сессия 05), импорт буферов, учёт лизингов и fence (`new_android_camera_preview` /
//!   `new_headless_camera_preview`); команды видоискателю и лента статистики AWB (`awb_statistics`);
//! * `config` — настройки; `present_history` — мост «id показа Vulkan -> кадр потока».
//!
//! Режимы показа: [`VulkanDisplayBackend::new_android`] — боевой (Android, окно оболочки);
//! `new_headless_presentation` — СТЕНД ТОЛЬКО ДЛЯ ПК: swapchain на `VK_EXT_headless_surface`.
//! Настоящее окно там не используется, но `NativeSurface` из вызова `attach` бэкенд удерживает
//! и возвращает в `detach`, чтобы протокол «окно отпущено -> квитанция» проверялся одинаково.

mod camera;
mod census;
mod config;
mod dual_cam;
mod mapping;
mod present_history;
mod present_time;
mod session;

#[cfg(target_os = "android")]
pub use camera::AndroidCameraImporter;
pub use camera::{
    CameraFeed, CameraFrameImporter, CameraImportError, CameraImporterFactory, SubmissionSerial,
    ViewfinderDenoiseRuntime,
};
#[cfg(feature = "test-support")]
pub use camera::{VIDEO_ENCODER_LANES, VideoProbeSinkBackend};
pub use config::VulkanBackendConfig;

use std::sync::Arc;

use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::error::GpuInitError;
use gpu_vulkan::swapchain::PresentationSurface;
use shell_contract::surface::{NativeSurface, SurfaceSize};

use crate::backend::{
    AttachError, BackendDiagnostics, BackendError, DisplayBackend, FrameCpuTiming, FrameGpuTiming, FrameTiming,
    PastPresentation, PresentOutcome,
};
use crate::camera_diagnostics::CameraStreamDiagnostics;
use crate::pipeline_cache_store::PipelineCacheSaver;
use crate::still::{StillCommand, StillCommandOutcome, StillWorkload};
use crate::ui_overlay::{UiOverlayCommand, UiOverlayOutcome};
use crate::viewfinder::{
    AutoExposureLinks, AwbStatisticsFeed, AwbStatisticsReader, VideoProbeCommand, VideoProbeCommandOutcome,
    ViewfinderCommand, ViewfinderCommandOutcome, ViewfinderDiagnostics, WhiteBalanceDiagnostics, WhiteLinks,
};
use camera::{
    AutoExposureParts, GpuMaker, ResidualGainLimits, StillDiagnostics, StillEngine, SystemStillClock, UiOverlayState,
    ViewfinderSettings, ViewfinderStats, VulkanStillGpu, VulkanStillSettings, WhiteBalanceParts,
};
use census::census_by_kind;
use session::{AttachedDisplay, CameraAttach};

const LOG_TARGET: &str = "fasticamera::render::vulkan";

/// Изображение видоискателя, прочитанное обратно (тестовый шов, фича `test-support`).
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, PartialEq)]
pub struct ViewfinderReadback {
    /// Ширина, пиксели.
    pub width: u32,
    /// Высота, пиксели.
    pub height: u32,
    /// Пиксели `[r, g, b, a]` построчно сверху вниз (значения, закодированные кривой экрана).
    pub pixels: Vec<[f32; 4]>,
}

/// Как окно из `attach` превращается в поверхность показа.
#[derive(Debug, Clone, Copy)]
enum PresentationMode {
    /// Боевой режим: окно Android передаётся цели во владение.
    #[cfg(target_os = "android")]
    AndroidWindow,
    /// Стенд ПК: цель работает на headless-surface, а окно хранит сам бэкенд.
    #[cfg(not(target_os = "android"))]
    HeadlessBench,
}

impl PresentationMode {
    /// Возвращает поверхность для цели и окно, которое бэкенд должен удержать сам.
    fn wrap_window(self, window: NativeSurface) -> (PresentationSurface, Option<NativeSurface>) {
        match self {
            #[cfg(target_os = "android")]
            PresentationMode::AndroidWindow => (PresentationSurface::Android(window), None),
            #[cfg(not(target_os = "android"))]
            PresentationMode::HeadlessBench => (PresentationSurface::Headless, Some(window)),
        }
    }
}

/// Бэкенд показа на Vulkan. Все методы вызываются из потока рендера.
pub struct VulkanDisplayBackend {
    /// Сохраняет кэш пайплайнов на диск (периодически и при остановке); держит свой клон контекста.
    pipeline_cache_saver: PipelineCacheSaver,
    context: GpuContext,
    config: VulkanBackendConfig,
    mode: PresentationMode,
    /// `None` — surface не присоединена.
    attached: Option<AttachedDisplay>,
    /// Сколько раз `detach` завершился ошибкой (в диагностику).
    detach_failures: u64,
    /// Источник кадров камеры; `None` — показывается тестовый паттерн.
    camera_feed: Option<CameraFeed>,
    /// Счётчики показа камеры по уже закрытым surface (текущая добавляется при опросе диагностики).
    camera_finished: CameraStreamDiagnostics,
    /// Настройки видоискателя: из конфига, дальше — командами; переживают пересоздание surface.
    viewfinder_settings: ViewfinderSettings,
    /// Статистика видоискателя за жизнь бэкенда. `None`, пока её держит сессия показа камеры
    /// (возвращается при освобождении surface).
    viewfinder_stats: Option<ViewfinderStats>,
    /// Лента статистики AWB (сессия показа публикует, читатель — `awb_statistics()`).
    awb_feed: AwbStatisticsFeed,
    /// Связка с владельцем белого (указания, ответы, источники). Пока указаний нет, белая временная D65.
    white_links: WhiteLinks,
    /// Ящики нашего AE (указания от движка, предложения движку). `None` — AE на потоке рендера выключен:
    /// подтяжка ISP равна 1, предложений нет (вендорский AE в композиции).
    auto_exposure: Option<AutoExposureLinks>,
    /// Источник кадра UI и счётчики UI-прохода (сессия 11): переживают пересоздание surface. Рендер UI
    /// (объекты GPU) живёт в пайплайнах цепочки показа и создаётся только при установленном источнике.
    ui_overlay: UiOverlayState,
    /// Сколько раз запрос приборов отозван из-за ухода источника UI (диагностика; живёт дольше цепочки показа).
    scope_withdrawals: u64,
    /// Движок снимков (сессия 14): выбор кадра «что было на экране», очередь, проявление. `None` — снимков нет,
    /// команды снимка завершаются честным `NotSecured` (поток рендера сам).
    still: Option<StillEngine<VulkanStillGpu>>,
    /// Профили и источник движения для продуктового шумодава видоискателя (сессия 09).
    denoise_runtime: ViewfinderDenoiseRuntime,
    /// Общий runtime шумодава для фабрики GPU снимков (не зависит от порядка builder-вызовов).
    shared_still_denoise_runtime: Arc<std::sync::Mutex<ViewfinderDenoiseRuntime>>,
    /// Жизненный сброс памяти шумодава, пришедший пока surface не была прикреплена.
    pending_denoise_reset: Option<denoise_model::MemoryResetCause>,
    /// Откуда шаги видео внутри тика берут «сейчас» (бой — реальные монотонные часы).
    video_step_clock: session::VideoStepClock,
}

impl VulkanDisplayBackend {
    /// Источник UI ушёл (снят, заменён, сломался) — запрос цветовых приборов отзывается: картинку прибора рисовать
    /// некому, а считать её впустую нельзя (инвариант «закрытые приборы ничего не стоят»). Отзыв идёт через владельца
    /// запроса (`ViewfinderSettings`), затем свежие настройки уходят в живую сессию показа, а СВЕЖИЙ запрос (без
    /// источника — «закрыто») сразу попадает в `ScopePass`: набор выводится сейчас, а не на следующем кадре (кадров
    /// может не быть: пауза), и никакой путь подготовки не построит объекты по устаревшему запросу.
    fn withdraw_scopes_if_ui_source_left(&mut self) {
        if !self.ui_overlay.take_source_lifetime_ended() {
            return;
        }
        if self.viewfinder_settings.withdraw_scopes() == camera::ScopeWithdrawal::Withdrawn {
            self.scope_withdrawals += 1;
            if let Some(display) = self.attached.as_mut() {
                display.apply_viewfinder_settings(self.viewfinder_settings.clone());
            }
        }
        self.prepare_scopes_between_frames();
    }

    /// Готовит объекты цветовых приборов МЕЖДУ кадрами (набор GPU и картинка под размер запроса), а не внутри записи
    /// кадра: создание пайплайнов в кадре рвёт vsync (то же правило, что у рендера UI). Зовётся после команды,
    /// подключения и конца кадра; когда готовить нечего, стоит несколько сравнений.
    fn prepare_scopes_between_frames(&mut self) {
        let demand = self
            .viewfinder_settings
            .effective_scope_demand(self.ui_overlay.source_presence());
        if let Some(display) = self.attached.as_mut() {
            display.prepare_scopes(demand);
        }
    }

    /// Создать рендер UI сразу при установке источника — МЕЖДУ кадрами, а не в первом кадре с UI:
    /// конвейеры и загрузка атласа (блокирующая) заняли бы время записи кадра и сорвали бы его vsync
    /// (ревью сессии 11). Цели показа ещё нет (surface не прикреплён) — рендер создастся лениво в
    /// первом кадре, как раньше; отказ здесь не фатален: запись кадра повторит попытку и учтёт ошибку.
    fn prepare_ui_renderer_between_frames(&mut self) {
        let Some(display) = self.attached.as_mut() else {
            return;
        };
        if let Err(error) = display.prepare_ui_overlay() {
            tracing::warn!(target: LOG_TARGET, %error, "рендер UI не создан при установке источника: повтор в кадре");
        }
    }

    /// Боевой конструктор для Android: профиль `AndroidDisplay` (swapchain, AHB, display timing).
    /// Ошибка — честный `GpuInitError` (нет Vulkan, расширения, слоя validation…).
    #[cfg(target_os = "android")]
    pub fn new_android(config: VulkanBackendConfig) -> Result<Self, GpuInitError> {
        Self::with_profile(config, DeviceProfile::AndroidDisplay, PresentationMode::AndroidWindow)
    }

    /// Конструктор СТЕНДА ПК: профиль `HeadlessPresentation` (swapchain на
    /// `VK_EXT_headless_surface`, без экрана и без display timing). Существует только для
    /// ПК-бенча и тестов потока рендера на настоящем драйвере; на телефоне не используется.
    #[cfg(not(target_os = "android"))]
    pub fn new_headless_presentation(config: VulkanBackendConfig) -> Result<Self, GpuInitError> {
        Self::with_profile(
            config,
            DeviceProfile::HeadlessPresentation,
            PresentationMode::HeadlessBench,
        )
    }

    /// Боевой конструктор Android с показом кадров камеры: предпросмотр RAW-мозаики вместо тестового
    /// паттерна. Буферы камеры импортируются в Vulkan без копий (`AndroidCameraImporter`).
    ///
    /// `white_links` — связка с владельцем белого: composition root создаёт её, писатель указаний и читатель
    /// ответов — у `camera-core`, реестр источников собирает композиция.
    #[cfg(target_os = "android")]
    pub fn new_android_camera_preview(
        config: VulkanBackendConfig,
        frames: raw_frame_stream::ViewfinderFrames,
        white_links: WhiteLinks,
    ) -> Result<Self, GpuInitError> {
        let cache_capacity = config.camera_import_cache_capacity;
        let feed = CameraFeed::new(
            frames,
            Box::new(move |context| Ok(Box::new(AndroidCameraImporter::new(context, cache_capacity)))),
        );
        let mut backend = Self::with_profile(config, DeviceProfile::AndroidDisplay, PresentationMode::AndroidWindow)?;
        backend.camera_feed = Some(feed);
        backend.white_links = white_links;
        Ok(backend)
    }

    /// Конструктор СТЕНДА ПК с показом кадров камеры: импорт буферов — через `make_importer` (на ПК нет
    /// `AHardwareBuffer`, тест подставляет синтетические источники). Остальное — боевой путь:
    /// опрос видоискателя, сабмит с ожиданием/экспортом fence, учёт лизингов. `white_links` —
    /// как у боевого конструктора (тест публикует указания через писателя ящика).
    #[cfg(not(target_os = "android"))]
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

    fn with_profile(
        config: VulkanBackendConfig,
        profile: DeviceProfile,
        mode: PresentationMode,
    ) -> Result<Self, GpuInitError> {
        // Контекст GPU с кэшем пайплайнов прошлого запуска и сохранитель этого кэша.
        let (context, pipeline_cache_saver) = PipelineCacheSaver::create_context(
            GpuContextConfig::new(profile, config.validation.clone()),
            &config.pipeline_cache,
        )?;
        let viewfinder_settings = ViewfinderSettings::from_config(&config.viewfinder).unwrap_or_else(|error| {
            // Конфиг проверяется `RenderLoopConfig::validate` до запуска; сюда попадает только конфиг,
            // собранный в обход проверки. Показ не ломаем: вся полезная область, ошибка — в журнал.
            tracing::error!(target: LOG_TARGET, %error, "секция viewfinder отвергнута: кадрирование по умолчанию");
            ViewfinderSettings {
                painter: config.viewfinder.painter,
                mosaic_path: config.viewfinder.mosaic_path,
                preview_scale: config.viewfinder.preview_scale,
                stages: isp_vulkan::viewfinder::IspStageSet::ALL,
                crop: crate::viewfinder::FramingCrop::Fixed(
                    camera_contract::viewfinder_crop::ViewfinderCrop::FULL_SENSOR,
                ),
                placement: config.viewfinder.placement,
                destination: crate::viewfinder::FramingDestination::Configured,
                headroom: crate::viewfinder::HeadroomBench::Disabled,
                look: std::sync::Arc::new(look_contract::LookSettings::NEUTRAL),
                tone_base: config.viewfinder.tone.base.into(),
                lens_shading: config.viewfinder.lens_shading.control(),
                scopes: None,
                scope_picture_side_limit_px: config.viewfinder.scopes.max_picture_side_px,
                gpu_work_suppression: crate::viewfinder::GpuWorkSuppression::NONE,
                denoise_mode: config.viewfinder.denoise.mode,
                denoise_alignment: config.viewfinder.denoise.alignment,
                denoise_policy: config.viewfinder.denoise.policy,
                denoise_strength: config.viewfinder.denoise.strength,
                dual_cam: crate::viewfinder::DualCamRenderConfig::default(),
            }
        });
        let viewfinder_stats = Some(ViewfinderStats::new(config.viewfinder.gpu_time_window_frames));
        let ui_overlay = UiOverlayState::new(config.viewfinder.gpu_time_window_frames);
        Ok(Self {
            pipeline_cache_saver,
            context,
            config,
            mode,
            attached: None,
            detach_failures: 0,
            camera_feed: None,
            camera_finished: CameraStreamDiagnostics::default(),
            viewfinder_settings,
            viewfinder_stats,
            awb_feed: AwbStatisticsFeed::new(),
            white_links: WhiteLinks::default(),
            auto_exposure: None,
            ui_overlay,
            scope_withdrawals: 0,
            still: None,
            denoise_runtime: ViewfinderDenoiseRuntime::default(),
            shared_still_denoise_runtime: Arc::new(std::sync::Mutex::new(ViewfinderDenoiseRuntime::default())),
            pending_denoise_reset: None,
            video_step_clock: session::VideoStepClock::default(),
        })
    }

    /// Тестовый режим: шаги видео внутри тика берут «сейчас» из `expected_present` кадра стенда (синтетическое
    /// время переворотов и стопов без сна). Бой всегда идёт по реальным монотонным часам.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_simulated_video_step_clock(mut self) -> Self {
        self.video_step_clock = session::VideoStepClock::SimulatedByFrameTiming;
        self
    }

    /// Передаёт бэкенду профили и источник движения для продуктового шумодава видоискателя и снимков (сессии 09–10).
    #[must_use]
    pub fn with_denoise_runtime(mut self, runtime: ViewfinderDenoiseRuntime) -> Self {
        self.denoise_runtime = runtime.clone();
        *self
            .shared_still_denoise_runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = runtime.clone();
        if let Some(still) = self.still.as_mut() {
            still.set_denoise_noise_table(runtime.noise_table);
        }
        self
    }

    /// Включает наш AE на потоке рендера: композиция передаёт ящики между рендером и движком камеры (писатель
    /// указаний и читатель предложений — у движка). Добавочный способ: конструкторы бэкенда не меняются, без
    /// этого вызова AE на потоке рендера выключен. Настройки берутся из `viewfinder.auto_exposure` конфига.
    #[must_use]
    pub fn with_auto_exposure(mut self, links: AutoExposureLinks) -> Self {
        self.auto_exposure = Some(links);
        self
    }

    /// Стартовый вид картинки видоискателя (решение 178): композиция отдаёт значения активного пресета ПРИ СБОРКЕ,
    /// поэтому первый же кадр рисуется с ними, а не с нейтралью до первой команды `SetLook`. Дальше вид меняется
    /// командами. Снимок этих значений не читает: он берёт вид из плана снимка.
    #[must_use]
    pub fn with_initial_look(mut self, look: std::sync::Arc<look_contract::LookSettings>) -> Self {
        self.viewfinder_settings.look = look;
        self
    }

    /// Стартовая модель основы тона видоискателя (решение 195): композиция отдаёт основу активного рецепта библиотеки
    /// ПРИ СБОРКЕ, поэтому первый кадр рисуется с ней, а не с умолчанием конфига (`viewfinder.tone.base`). Дальше
    /// основа меняется командой `SetToneBase`. Снимок эту основу не читает: он берёт её из плана снимка.
    #[must_use]
    pub fn with_initial_tone_base(mut self, model: look_contract::ToneBaseModel) -> Self {
        self.viewfinder_settings.tone_base = model;
        self
    }

    /// Включает снимки без задержки затвора (сессия 14): композиция отдаёт потребителя кольца снимков того же
    /// потока, что и видоискатель. Добавочный способ, как `with_auto_exposure`: без вызова (или без источника
    /// кадров камеры) снимков нет. Настройки — `VulkanBackendConfig::still`.
    #[must_use]
    pub fn with_still_capture(mut self, ring: raw_frame_stream::SnapshotRingFrames) -> Self {
        let Some(feed) = self.camera_feed.as_ref() else {
            tracing::warn!(target: LOG_TARGET, "снимки включены без источника кадров камеры: игнорируются");
            return self;
        };
        let settings = VulkanStillSettings::from_config(&self.config.still, self.config.teardown_timeout);
        let maker: GpuMaker<VulkanStillGpu> = VulkanStillGpu::maker_with_denoise(
            &self.context,
            settings,
            &feed.make_importer,
            Arc::clone(&self.shared_still_denoise_runtime),
        );
        self.still = Some(
            StillEngine::new(
                self.config.still,
                self.config.viewfinder.tone,
                ResidualGainLimits::of(&self.config.viewfinder.auto_exposure),
                ring,
                maker,
                Box::new(SystemStillClock),
            )
            .with_look_model(std::sync::Arc::new(self.config.viewfinder.look_model.clone()))
            .with_denoise_noise_table(self.denoise_runtime.noise_table.clone()),
        );
        self
    }

    /// Учёт снимков (`None` — снимков нет).
    pub fn still_diagnostics(&self) -> Option<StillDiagnostics> {
        self.still.as_ref().map(StillEngine::diagnostics)
    }

    /// Подаёт записи показа драйвера движку снимков, как если бы их вычерпал `drain_past_presentations`
    /// (тестовый шов, фича `test-support`: на ПК записей display timing нет).
    #[cfg(feature = "test-support")]
    pub fn inject_past_presentations(&mut self, presentations: &[PastPresentation]) {
        if let Some(still) = self.still.as_mut() {
            still.ingest_presentations(presentations);
        }
    }

    /// Читатель статистики AWB видоискателя (latest-wins, с кадром и меткой сенсора). Composition root
    /// берёт его до запуска потока рендера и отдаёт будущему владельцу AWB (сессия 08).
    pub fn awb_statistics(&self) -> AwbStatisticsReader {
        self.awb_feed.reader()
    }

    /// Читает изображение видоискателя присоединённой surface (тестовый шов, фича `test-support`):
    /// размер и пиксели `[r, g, b, a]` построчно сверху вниз. `Ok(None)` — нет surface, камеры или кадра.
    #[cfg(feature = "test-support")]
    pub fn read_viewfinder_image(&self) -> Result<Option<ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        match self.attached.as_ref() {
            Some(display) => display.read_viewfinder_image(),
            None => Ok(None),
        }
    }

    /// Пересоздаёт всё, что зависит от формата цели, как при смене формата в `resize` (тестовый шов, фича
    /// `test-support`: на headless-стенде формат цели не меняется, а путь пересоздания должен проверяться). Затем
    /// тот же шаг, что в `resize`: объекты приборов поднимаются по свежему запросу.
    #[cfg(feature = "test-support")]
    pub fn rebuild_for_format_change_for_tests(&mut self) -> Result<(), BackendError> {
        let rebuilt = match self.attached.as_mut() {
            Some(display) => display.rebuild_painter(),
            None => Err(BackendError {
                operation: "rebuild_for_format_change_for_tests".to_owned(),
                reason: "surface не присоединена".to_owned(),
            }),
        };
        self.prepare_scopes_between_frames();
        rebuilt
    }

    /// Счётчики цветового прибора последней записи (тестовый шов, фича `test-support`). `Ok(None)` — нет surface,
    /// камеры или набора объектов приборов.
    #[cfg(feature = "test-support")]
    pub fn read_scope_counters(&self) -> Result<Option<scope_model::ScopeCounters>, isp_vulkan::scopes::ScopeError> {
        match self.attached.as_ref() {
            Some(display) => display.read_scope_counters(),
            None => Ok(None),
        }
    }

    /// Картинка цветового прибора последней записи (тестовый шов, фича `test-support`).
    #[cfg(feature = "test-support")]
    pub fn read_scope_picture(
        &self,
    ) -> Result<Option<isp_vulkan::scopes::PictureReadback>, isp_vulkan::scopes::ScopeError> {
        match self.attached.as_ref() {
            Some(display) => display.read_scope_picture(),
            None => Ok(None),
        }
    }

    /// Читает содержимое удержанного кадра присоединённой surface (тестовый шов, фича `test-support`).
    /// `Ok(None)` — нет surface, камеры или удержания.
    #[cfg(feature = "test-support")]
    pub fn read_held_image(&self) -> Result<Option<ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        match self.attached.as_ref() {
            Some(display) => display.read_held_image(),
            None => Ok(None),
        }
    }

    /// Диагностика видоискателя (`None` — камеры нет): живой сессии, иначе накопленная бэкендом.
    fn viewfinder_diagnostics(&mut self) -> Option<ViewfinderDiagnostics> {
        self.camera_feed.as_ref()?;
        if let Some(mut live) = self.attached.as_mut().and_then(AttachedDisplay::viewfinder_diagnostics) {
            // UI-проход принадлежит бэкенду, а не сессии: его счётчики дописываются здесь.
            live.ui_overlay = self.ui_overlay.snapshot();
            live.scopes.withdrawals = self.scope_withdrawals;
            return Some(live);
        }
        let settings = self.viewfinder_settings.clone();
        let stats = self
            .viewfinder_stats
            .get_or_insert_with(|| ViewfinderStats::new(self.config.viewfinder.gpu_time_window_frames));
        // Сессии показа нет — объектов стенда V4 тоже нет (освобождены вместе с сессией).
        let mut snapshot = stats.snapshot(
            &settings,
            camera::HeadroomLiveState::default(),
            WhiteBalanceDiagnostics::idle(),
        );
        snapshot.ui_overlay = self.ui_overlay.snapshot();
        snapshot.scopes.withdrawals = self.scope_withdrawals;
        snapshot.denoise.denoise_gpu_bytes = 0;
        snapshot.denoise.alignment_gpu_bytes = 0;
        Some(snapshot)
    }

    /// Взводит одноразовый тестовый шов отказа в присоединённой цели (feature `fault-injection`):
    /// например, изобразить зависший GPU, чтобы пройти путь «detach не удался» детерминированно.
    #[cfg(feature = "fault-injection")]
    pub fn inject_fault(&mut self, fault: gpu_vulkan::swapchain::InjectedFault) -> Result<(), BackendError> {
        match self.attached.as_mut() {
            Some(display) => display.inject_fault(fault),
            None => Err(BackendError {
                operation: "inject_fault".to_owned(),
                reason: "surface не присоединена".to_owned(),
            }),
        }
    }

    /// Сколько показов текущей цепочки ждут записи display timing (feature `fault-injection`,
    /// тестовый шов); `None` — surface не присоединена.
    #[cfg(feature = "fault-injection")]
    pub fn present_history_len(&self) -> Option<usize> {
        self.attached.as_ref().map(AttachedDisplay::present_history_len)
    }

    /// Контекст GPU бэкенда (дёшево клонируется). Нужен снаружи, чтобы до запуска потока
    /// снять базовую линию живых объектов и после — проверить, что они вернулись.
    pub fn context(&self) -> &GpuContext {
        &self.context
    }
}

impl DisplayBackend for VulkanDisplayBackend {
    fn attach(&mut self, surface: NativeSurface, size: SurfaceSize) -> Result<(), AttachError> {
        if self.attached.is_some() {
            // Поток обязан сначала отсоединить прежнюю surface; новая уничтожается здесь.
            return Err(AttachError::SurfaceRejected(BackendError {
                operation: "attach".to_owned(),
                reason: "бэкенд уже держит surface: сначала detach".to_owned(),
            }));
        }
        let (presentation, held_surface) = self.mode.wrap_window(surface);
        let camera = self.camera_feed.as_ref().map(|feed| CameraAttach {
            feed,
            settings: self.viewfinder_settings.clone(),
            stats: &mut self.viewfinder_stats,
            gpu_time_window_frames: self.config.viewfinder.gpu_time_window_frames,
            awb_feed: &self.awb_feed,
            white_balance: WhiteBalanceParts {
                config: self.config.viewfinder.white_balance,
                links: self.white_links.clone(),
            },
            auto_exposure: self.auto_exposure.as_ref().map(|links| AutoExposureParts {
                config: self.config.viewfinder.auto_exposure,
                directives: links.directives.clone(),
                proposals: links.proposals.clone(),
            }),
            denoise_runtime: self.denoise_runtime.clone(),
            initial_denoise_reset: self.pending_denoise_reset.take(),
        });
        let display = AttachedDisplay::attach(&self.context, &self.config, presentation, held_surface, size, camera)?;
        self.attached = Some(display);
        // Запрос приборов мог пережить предыдущую surface: объекты поднимаем до первого кадра новой.
        self.prepare_scopes_between_frames();
        Ok(())
    }

    fn resize(&mut self, size: SurfaceSize) -> Result<(), BackendError> {
        let resized = match self.attached.as_mut() {
            Some(display) => display.resize(size),
            None => Err(BackendError {
                operation: "resize".to_owned(),
                reason: "surface не присоединена".to_owned(),
            }),
        };
        // Смена формата цели сбросила объекты приборов: поднимаем их по свежему запросу, до первого кадра.
        self.prepare_scopes_between_frames();
        resized
    }

    fn render_and_present(&mut self, timing: FrameTiming) -> PresentOutcome {
        let outcome = match self.attached.as_mut() {
            Some(display) => display.render_and_present(timing, &mut self.ui_overlay, self.video_step_clock),
            None => PresentOutcome::Failed(BackendError {
                operation: "render_and_present".to_owned(),
                reason: "surface не присоединена".to_owned(),
            }),
        };
        // Источник UI мог уйти внутри кадра (паника, отказ создания рендера): запрос приборов отзывается со
        // следующего кадра, этот уже записан.
        self.withdraw_scopes_if_ui_source_left();
        // Кадр отправлен: если набор приборов выведен (кадр не ушёл, ошибка GPU) или размер запроса изменился,
        // поднимаем его до следующего кадра, а не внутри него.
        self.prepare_scopes_between_frames();
        self.pipeline_cache_saver.tick(std::time::Instant::now()); // только решает «пора»; работа — в потоке сохранения
        outcome
    }

    fn detach(&mut self) -> Option<NativeSurface> {
        // Surface уходит: не захваченные снимки получают итог, захваченные доводятся без экрана (решение 150).
        // GPU снимков здесь не ждётся — бюджет квитанции освобождения тратится только на цепочку показа.
        if let Some(still) = self.still.as_mut() {
            still.on_detach();
        }
        let display = self.attached.take()?;
        let report = display.release();
        if let Some(camera) = &report.camera {
            self.camera_finished = self
                .camera_finished
                .combined_with(camera, self.config.camera_present_history_capacity);
        }
        if let Some(viewfinder) = report.viewfinder {
            self.viewfinder_stats = Some(viewfinder);
        }
        if let Some(error) = &report.error {
            // Окно возвращаем всё равно (иначе оболочка ждала бы таймаут), но ошибку не прячем.
            self.detach_failures += 1;
            tracing::error!(
                target: LOG_TARGET,
                %error,
                "detach завершился ошибкой: окно возвращено оболочке и квитанция будет подтверждена, но VkSurfaceKHR/swapchain/кольцо кадров/пайплайн утекли; утёкшая VkSurfaceKHR может удерживать подключение производителя к окну"
            );
        }
        report.surface
    }

    fn diagnostics(&mut self) -> BackendDiagnostics {
        let validation = self.context.validation_report();
        let snapshot = self.context.live_objects();
        let live_objects = u64::try_from(snapshot.total()).unwrap_or(u64::MAX);
        let live_objects_by_kind = census_by_kind(&snapshot);
        let display = self.attached.as_ref().and_then(AttachedDisplay::display_info);
        let camera = self.camera_feed.as_ref().map(|_| {
            let live = self.attached.as_ref().and_then(AttachedDisplay::camera_diagnostics);
            match live {
                Some(live) => self
                    .camera_finished
                    .combined_with(&live, self.config.camera_present_history_capacity),
                None => self.camera_finished.clone(),
            }
        });
        let viewfinder = self.viewfinder_diagnostics();
        let still = self.still_diagnostics();
        BackendDiagnostics {
            camera,
            viewfinder,
            still,
            live_objects,
            live_objects_by_kind,
            validation_errors: validation.errors,
            validation_warnings: validation.warnings,
            detach_failures: self.detach_failures,
            display,
            known_deviations: validation.known_deviations,
        }
    }

    fn drain_past_presentations(&mut self) -> Vec<PastPresentation> {
        let drained = match self.attached.as_mut() {
            Some(display) => display.drain_past_presentations(),
            None => Vec::new(),
        };
        // Единственный потребитель записей драйвера — этот метод; снимкам они нужны для доказательства
        // «какой кадр был на экране в момент нажатия», поэтому копия уходит и им.
        if let Some(still) = self.still.as_mut() {
            still.ingest_presentations(&drained);
        }
        drained
    }

    fn take_frame_cpu_timing(&mut self) -> Option<FrameCpuTiming> {
        self.attached.as_mut()?.take_frame_cpu_timing()
    }

    fn drain_frame_gpu_timings(&mut self) -> Vec<FrameGpuTiming> {
        self.attached
            .as_mut()
            .map(AttachedDisplay::drain_frame_gpu_timings)
            .unwrap_or_default()
    }

    fn apply_viewfinder_command(&mut self, command: ViewfinderCommand) -> ViewfinderCommandOutcome {
        if self.camera_feed.is_none() {
            return ViewfinderCommandOutcome::Unsupported;
        }
        // Приборы нужны только для UI: `Show` без источника отвергается (контракт `ViewfinderCommand::Scopes`).
        let outcome = self
            .viewfinder_settings
            .apply_with_ui_source(command, self.ui_overlay.source_presence());
        if let ViewfinderCommandOutcome::Rejected { reason } = &outcome {
            tracing::warn!(target: LOG_TARGET, %reason, "команда видоискателя отвергнута");
        }
        if outcome == ViewfinderCommandOutcome::Applied
            && let Some(display) = self.attached.as_mut()
        {
            display.apply_viewfinder_settings(self.viewfinder_settings.clone());
            // Показ приборов или смена размера картинки: объекты готовятся сейчас, между кадрами.
            self.prepare_scopes_between_frames();
        }
        outcome
    }

    fn apply_still_command(&mut self, command: StillCommand) -> StillCommandOutcome {
        let attached = self.attached.is_some();
        match self.still.as_mut() {
            // Снимок берёт кадр, бывший на экране в момент нажатия; без surface экрана нет — итог сразу
            // (`RendererStopped`). Цель кодера (`Target`) без surface принимается: захваченный снимок её ждёт.
            Some(still) => match command {
                StillCommand::Begin(begin) if !attached => {
                    still.refuse_begin_without_surface(begin);
                    StillCommandOutcome::Accepted
                }
                command => {
                    let outcome = still.apply_command(command);
                    if still.take_burst_viewfinder_bypass()
                        && let Some(display) = self.attached.as_mut()
                    {
                        display.notify_still_burst_bypass(std::time::Instant::now());
                    }
                    outcome
                }
            },
            None => StillCommandOutcome::unsupported(command),
        }
    }

    fn advance_stills(&mut self) {
        let gyro_ring = self.attached.as_ref().and_then(AttachedDisplay::denoise_gyro_ring);
        let Some(still) = self.still.as_mut() else {
            return;
        };
        if let Some(feed) = self.attached.as_mut().and_then(AttachedDisplay::take_still_feed) {
            still.ingest_feed(feed);
        }
        still.set_gyro_ring(gyro_ring);
        still.advance();
    }

    fn still_workload(&self) -> StillWorkload {
        self.still.as_ref().map_or(StillWorkload::Idle, StillEngine::workload)
    }

    fn presentation_resumed(&mut self) {
        if let Some(display) = self.attached.as_mut() {
            display.forget_shown_frame();
            display.note_denoise_lifecycle_reset(denoise_model::MemoryResetCause::ReturnedFromBackground);
        } else {
            self.pending_denoise_reset = Some(denoise_model::MemoryResetCause::ReturnedFromBackground);
        }
    }

    fn note_surface_lost(&mut self) {
        if let Some(display) = self.attached.as_mut() {
            display.note_denoise_lifecycle_reset(denoise_model::MemoryResetCause::SurfaceLost);
        } else {
            self.pending_denoise_reset = Some(denoise_model::MemoryResetCause::SurfaceLost);
        }
    }

    fn abandon_stills(&mut self) {
        if let Some(still) = self.still.as_mut() {
            still.abandon_all();
        }
    }

    fn apply_ui_overlay_command(&mut self, command: UiOverlayCommand) -> UiOverlayOutcome {
        // UI рисуется только поверх видоискателя камеры (фон стекла — его изображение): без камеры команда
        // не поддержана, а источник из `Install` уничтожается здесь же.
        if self.camera_feed.is_none() {
            return UiOverlayOutcome::Unsupported;
        }
        let installs_source = matches!(command, UiOverlayCommand::Install(_));
        let outcome = self.ui_overlay.apply(command);
        // Снятие или замена источника отзывает запрос приборов: свежий экран начинается без них.
        self.withdraw_scopes_if_ui_source_left();
        if installs_source && outcome == UiOverlayOutcome::Applied {
            self.prepare_ui_renderer_between_frames();
        }
        outcome
    }

    fn apply_video_probe_command(&mut self, command: VideoProbeCommand) -> VideoProbeCommandOutcome {
        let Some(feed) = self.camera_feed.as_mut() else {
            return command.unsupported();
        };
        let Some(display) = self.attached.as_mut() else {
            return command.reject_without_display("surface показа не присоединена");
        };
        display.apply_video_probe_command(self.mode, command, &mut feed.video_memory)
    }

    fn run_video_steps(&mut self, now: shell_contract::clock::MonotonicNanos) {
        if let Some(display) = self.attached.as_mut() {
            display.run_video_steps(now);
        }
    }

    fn video_workload(&self) -> crate::viewfinder::VideoWorkload {
        self.attached
            .as_ref()
            .map_or(crate::viewfinder::VideoWorkload::Idle, AttachedDisplay::video_workload)
    }
}
