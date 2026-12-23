//! Запуск потока рендера в общей сборке (перенесено из Android-сборки `shell_wiring`, sim-06).
//!
//! Платформенное здесь одно: бэкенд показа строит [`DisplayPlatform`] (своя поверхность и импорт кадров). Цепочка
//! `with_*` рендера, такт экрана из службы `vsync` оболочки и тексты причин отказа — те же, что были на Android.

use std::sync::Arc;

use frame_journal::JournalSink;
use gpu_vulkan::validation::ValidationMode;
use look_contract::LookRecipe;
use raw_frame_stream::RawFrameStream;
use render_loop::config::RenderLoopConfig;
use render_loop::pipeline_cache_store::SharedPipelineCacheStore;
use render_loop::reference_frames::SharedReferenceExchange;
use render_loop::thread::{RenderLoopParts, VsyncFrameClock};
use render_loop::viewfinder::AutoExposureLinks;
use render_loop::vulkan_backend::{ViewfinderDenoiseRuntime, VulkanBackendConfig};
use shell_contract::commands::ShellCommands;
use shell_contract::performance_hint::PerformanceHintService;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::vsync::VsyncSource;

use super::platform_parts::DisplayPlatform;
use crate::auto_exposure_link::RenderAutoExposure;
use crate::camera_wiring::RenderLinks;
use crate::gpu_services::ValidationState;
use crate::render_wiring::RenderRuntime;

/// Всё, из чего собирается поток рендера.
pub(super) struct RenderStart<'start> {
    pub render_config: &'start RenderLoopConfig,
    pub validation: ValidationMode,
    pub display: &'start dyn DisplayPlatform,
    /// Такт экрана: подписка берётся ПОСЛЕ того, как бэкенд построен (как и раньше).
    pub vsync: &'start dyn VsyncSource,
    pub commands: Arc<dyn ShellCommands>,
    pub performance_hints: Arc<dyn PerformanceHintService>,
    pub raw_stream: &'start RawFrameStream,
    pub secondary_raw_stream: &'start RawFrameStream,
    pub links: RenderLinks,
    pub denoise_runtime: ViewfinderDenoiseRuntime,
    pub initial_look: LookRecipe,
    pub pipeline_cache: SharedPipelineCacheStore,
    /// Обмен о кадрах-эталонах сцены (FR124); пока закрыт, рендер его только замечает.
    pub reference_frames: SharedReferenceExchange,
    pub journal: JournalSink,
    /// Часы приложения: по ним поток рендера отмеряет сроки и метит кадры.
    pub time: SharedTimeSource,
}

/// Поднимает GPU, vsync и поток рендера. Любой отказ — `RenderRuntime::unavailable` с причиной: приложение живёт,
/// а камера узнаёт, что нашему AE мерить некому.
pub(super) fn start_render(start: RenderStart<'_>) -> (RenderRuntime, RenderAutoExposure) {
    match try_start_render(start) {
        Ok(runtime) => (runtime, RenderAutoExposure::Connected),
        Err(reason) => {
            let unavailable = RenderAutoExposure::Unavailable { reason: reason.clone() };
            (RenderRuntime::unavailable(reason), unavailable)
        }
    }
}

/// Собирает бэкенд показа и запускает поток рендера; `Err` — словесная причина отказа.
fn try_start_render(start: RenderStart<'_>) -> Result<RenderRuntime, String> {
    let RenderStart {
        render_config,
        validation,
        display,
        vsync,
        commands,
        performance_hints,
        raw_stream,
        secondary_raw_stream,
        links,
        denoise_runtime,
        initial_look,
        pipeline_cache,
        reference_frames,
        journal,
        time,
    } = start;
    let RenderLinks { white, auto_exposure } = links;
    let backend_config = VulkanBackendConfig::from_render_config(render_config, validation.clone())
        .map_err(|error| format!("настройки бэкенда рендера: {error}"))?
        .with_pipeline_cache_store(pipeline_cache)
        .with_reference_frames(reference_frames);
    // Режим показа камеры всегда: видоискатель отдаёт кадры, пока камера не стримит — рисуется чёрное.
    // Поверхность и импорт кадров — платформы; всё, что ниже, одно на все платформы.
    let backend = display
        .open_camera_preview(backend_config, raw_stream.viewfinder(), white)
        .map_err(|error| format!("GPU не поднялся: {error}"))?
        .with_secondary_camera_frames(secondary_raw_stream.viewfinder())
        .with_denoise_runtime(denoise_runtime)
        // Стартовый вид — активный пресет из файла: ручки и основа действуют с первого кадра (решения 99, 195).
        .with_initial_look(Arc::new(initial_look.settings))
        .with_initial_tone_base(initial_look.base)
        // Журнал «чёрный ящик»: цепочкой после конструктора и ДО присоединения surface (см. `with_journal`).
        .with_journal(journal);
    // Снимки без задержки затвора (сессия 14): рендер берёт кадры из кольца снимков того же потока камеры.
    let backend = backend.with_still_capture(raw_stream.snapshot_ring());
    // Наш AE (08a): рендер меряет сцену и пишет предложения движку, читает его указания. `None` —
    // у камеры вендорский AE (`camera.exposure_controller = "vendor"`, A/B): рендеру мерить нечего,
    // подтяжка ISP остаётся единичной.
    let backend = match auto_exposure {
        Some(render_end) => backend.with_auto_exposure(AutoExposureLinks {
            directives: render_end.directives,
            proposals: render_end.proposals,
        }),
        None => backend,
    };
    let subscription = vsync
        .start_vsync()
        .map_err(|error| format!("vsync не запущен: {error}"))?;
    let parts = RenderLoopParts {
        config: render_config.clone(),
        backend,
        clock: VsyncFrameClock::new(subscription),
        time,
        commands,
        // ADPF: поток рендера сам создаст сессию на себя, если `render.adpf.mode = enabled`
        // (по умолчанию выключено) или его включит команда сценария.
        performance_hints,
    };
    RenderRuntime::spawn(parts, ValidationState::of(&validation))
        .map_err(|error| format!("поток рендера не запущен: {error}"))
}
