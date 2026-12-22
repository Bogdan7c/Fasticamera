//! Объекты GPU показа камеры и запись команд кадра видоискателя.
//!
//! [`CameraPipelines`] владеет всем, что записывается в кадры цели показа: отладочной мозаикой (05),
//! ISP видоискателя, компоновщиком и метками времени кадра. Поэтому, как и прежде пайплайн мозаики,
//! уничтожается только после того, как цель освободила GPU (`DisplayChain::release` в `session.rs`
//! бэкенда). Решений о лизингах здесь нет: что рисовать и что возвращать камере, решает
//! `CameraSession`, сюда приходят готовые источники и план владения.
//!
//! # Порядок команд нового кадра (один сабмит)
//! 1. сброс меток кадра, точка «начало»;
//! 2. возврат камере прежнего кадра отладочной мозаики, если он ещё на руках (стадия Fragment);
//! 3. приём кадра у камеры для compute (`QUEUE_FAMILY_FOREIGN → наша очередь`);
//! 4. слитый проход ISP → изображение видоискателя (читатель — компоновщик, Fragment);
//! 5. дополнительный читатель того же кадра, если есть ([`AcquiredSourceReader`]: стенд V4) — пока
//!    кадр ещё принят для compute;
//! 6. возврат кадра камере (`наша очередь → FOREIGN`) — RAW больше не читается никогда;
//! 7. точка «ISP готов»; компоновка изображения на экран; точка «компоновка готова».
//! 8. (только если установлен источник UI) проход UI поверх компоновки и точка «UI готов»
//!    (`ui_pass`): ставится вызывающим отдельно после шага 7 — запись видоискателя от UI не зависит.
//!    Рисуется и поверх ЧЁРНОГО кадра (камеры нет, кадра ещё не было, скрытый кадр AWB, отказ ISP): тогда
//!    у стекла фон `Absent` чёрный. Исключение — отладочная мозаика и тестовая картинка: они без UI.
//!
//! Шаги 3 и 6 записываются ВСЕГДА вместе: даже если ISP отказал, кадр принят и тем же сабмитом
//! возвращён, а сабмит ждёт acquire-fence камеры — поэтому возврат лизинга с fence этого сабмита
//! корректен при любом исходе записи ISP.

use ash::vk;
use gpu_vulkan::compositor::{BackgroundColor, CompositeRequest, ImageCompositor, LogicalRect};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::raw_mosaic_preview::{MosaicSource, RawMosaicPreview};
use gpu_vulkan::source_window::{HorizontalMirror, SourceWindow};
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::DisplayTargetInfo;
use isp_model::params::IspParams;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{
    IspStageSet, PreviewGridPlan, ViewfinderError, ViewfinderFrontPass, ViewfinderGeometry, ViewfinderIsp,
    ViewfinderIspConfig, ViewfinderSlotReport,
};

use super::placement::{PlaneSize, logical_target_size, resolve_destination};
use super::viewfinder_stats::{
    DenoiseStats, FRAME_POINT_COMPOSE_DONE, FRAME_POINT_ISP_DONE, FRAME_POINT_START, FRAME_POINTS,
};
use crate::config::{
    ScopesConfig, UiOverlayConfig, ViewfinderDenoiseAlignment, ViewfinderDenoiseMode, ViewfinderDenoisePolicy,
};
use crate::viewfinder::{EffectivePlacement, ViewfinderMosaicPath};
use crate::vulkan_backend::camera::denoise_runtime::ViewfinderDenoiseRuntime;
use shell_contract::time_source::SharedTimeSource;

mod denoise_journal;
pub(in crate::vulkan_backend::camera) mod denoise_summaries;
mod display_roll;
#[cfg(test)]
mod display_roll_tests;
mod frame_target;
pub(in crate::vulkan_backend::camera) mod front_levels;
mod held;
mod mosaic_path;
pub(in crate::vulkan_backend::camera) mod motion_bridge;
mod pip_pass;
#[cfg(test)]
mod scope_frame_tests;
mod scope_labels_publisher;
mod scope_pass;
#[cfg(test)]
mod screen_tests;
pub(in crate::vulkan_backend::camera) mod step_gpu_timer;
mod ui_pass;
pub(in crate::vulkan_backend::camera) mod video_chain;
mod video_step;
pub(in crate::vulkan_backend::camera) mod viewfinder_denoise;
pub(in crate::vulkan_backend::camera) mod viewfinder_denoise_policy;

pub use frame_target::{EncoderWrite, FrameTarget, IspTarget};
pub use held::ShowFrameAs;
pub(in crate::vulkan_backend::camera) use held::mirror_of;
pub(in crate::vulkan_backend::camera) use pip_pass::StagedDisplayPip;
use scope_pass::ScopePass;
#[cfg(test)]
pub use ui_pass::ReadyUi;
use ui_pass::UiPass;
pub use ui_pass::UiTick;

const LOG_TARGET: &str = "fasticamera::render::camera";

/// Не удалось создать объекты GPU показа камеры.
#[derive(Debug, thiserror::Error)]
pub enum CameraPipelinesError {
    /// Пайплайн мозаики, компоновщик или метки времени.
    #[error("GPU: {0}")]
    Gpu(#[from] GpuError),
    /// ISP видоискателя.
    #[error("ISP видоискателя: {0}")]
    Isp(#[from] ViewfinderError),
}

/// Ещё один читатель НОВОГО кадра камеры в том же сабмите (стенд V4): записывается после ISP
/// видоискателя, пока кадр принят для compute, и до его возврата камере. Барьер возврата
/// (`ConsumerStage::Compute`) покрывает чтения обоих. Ошибки читатель учитывает сам: запись кадра
/// видоискателя от него не зависит.
pub trait AcquiredSourceReader {
    /// Записывает чтение `source` в `command_buffer` слота `frame_slot`.
    fn record_while_acquired(&mut self, command_buffer: vk::CommandBuffer, frame_slot: usize, source: &MosaicSource);
}

/// Выводить ли обработанный кадр на экран.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IspPresentation {
    /// Скомпоновать изображение видоискателя на экран.
    Show,
    /// Кадр обработан (нужна статистика AWB), но на экран не выводится: цвет ещё не известен (холодный
    /// старт AWB, решение 65). Вместо изображения — чёрный кадр.
    HideUntilColorKnown,
}

/// Новый кадр для ISP.
#[derive(Debug, Clone, Copy)]
pub struct NewIspFrame<'a> {
    /// Номер сабмита этого кадра (для подложки изображения, из которой приборы берут барьер чтения).
    pub submission: gpu_vulkan::backdrop::SubmissionSerial,
    /// Кадр камеры (ещё в собственности камеры: приём записывается здесь).
    pub source: &'a MosaicSource,
    /// Параметры ISP.
    pub params: &'a IspParams,
    /// Полезная область, кадрирование, ориентация сенсора.
    pub geometry: ViewfinderGeometry,
    /// Включённые стадии.
    pub stages: IspStageSet,
    /// Каким путём мозаика идёт в ISP (`Fused` — слитый проход, `CleanedMosaic` — через передний проход).
    pub mosaic_path: ViewfinderMosaicPath,
    /// Эффективный режим шумодава видоискателя (учитывает подавление стадии замером бюджета).
    #[allow(dead_code)]
    pub denoise_mode: ViewfinderDenoiseMode,
    /// Предварительно решённый план сетки превью (для `CleanedMosaic + ScreenSize`; `None` на `Fused` и `FullSensor`).
    pub preview_plan: Option<PreviewGridPlan>,
    /// Поколение потока камеры для проверки принадлежности очищенной мозаики потоку.
    pub stream: StreamGeneration,
    /// Номер кадра (`FrameSequence`) для подложки стекла и очищенной мозаики.
    pub frame_number: u64,
    /// Что реально положить на экран (решение машины непрерывности: живое, удержанное или чёрное).
    pub show: ShowFrameAs,
    /// Зеркало изображения этого кадра при показе (фронтальная камера). Запоминается вместе с картинкой:
    /// перекомпоновка без нового кадра зеркалит её так же.
    pub mirror: HorizontalMirror,
    /// Стабилизационная 2D-сетка варпа для `VideoFastIsp` (при активной стабилизации видео).
    pub warp_grid: Option<&'a isp_vulkan::video::VideoWarpGrid>,
    /// Факты о горизонте этого кадра (`None` — стабилизатор кадр не обработал). Видеоцепочка защёлкивает их вместе с
    /// кадром: по ним превью контр-вращает показ («окно в мир»).
    pub horizon: Option<crate::viewfinder::VideoHorizonFacts>,
}

/// Чем кончилась запись кадра видоискателя.
#[derive(Debug)]
pub struct IspFrameRecording {
    /// Прошёл ли кадр через ISP (`Err` — причина отказа; кадр всё равно возвращён камере).
    pub isp: Result<(), ViewfinderError>,
    /// Что попало на экран.
    pub screen: ScreenContent,
    /// Сколько раз не удалось записать метку времени.
    pub timing_failures: u64,
}

/// Что попало на экран.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenContent {
    /// Изображение видоискателя.
    Viewfinder {
        /// Прямоугольник изображения на логической цели: посчитан ОДИН раз на кадр и общий для компоновщика и
        /// для фона стекла UI (они не могут разойтись).
        destination: LogicalRect,
    },
    /// Удержанный последний кадр (смена объектива, сессия 13). Прямоугольник — как у `Viewfinder`.
    Held {
        /// Прямоугольник удержанного кадра на логической цели.
        destination: LogicalRect,
    },
    /// Чёрный: компоновать нечего или компоновщик отказал (причина в тексте).
    Black { compose_failure: Option<String> },
}

/// Итоги слота, собранные после его fence.
#[derive(Debug)]
pub struct SlotCollection {
    /// Итоги ISP (время прохода, статистика AWB).
    pub isp: Result<ViewfinderSlotReport, ViewfinderError>,
    /// Метки кадра видоискателя.
    pub frame: Result<TimestampCollect, GpuError>,
    /// Освобождение набора дескрипторов компоновщика слота.
    pub compositor: Result<(), GpuError>,
    /// Освобождение слота рендера UI (без рендера — `Ok`).
    pub ui: Result<(), ui_render_vulkan::UiRenderError>,
    /// GPU-время стадий шага видео (только слот шага, чей сабмит закончился и дошёл до конца видеоцепочки).
    pub step_gpu: Option<crate::path_timing::StepGpuSample>,
}

/// Объекты GPU показа камеры (см. модуль).
pub struct CameraPipelines {
    /// Отладочная мозаика 05 и чёрный кадр.
    pub preview: RawMosaicPreview,
    isp: ViewfinderIsp,
    mosaic_path: mosaic_path::MosaicPathState,
    compositor: ImageCompositor,
    pip_compositor: Option<gpu_vulkan::pip_compositor::PipCompositor>,
    target_format: vk::Format,
    frames_in_flight: usize,
    staged_pip: Option<StagedDisplayPip>,
    pip_composed_in_last_frame: bool,
    /// Поворот показа: что реально ушло в компоновщик и какие показы шли без него.
    display_roll: display_roll::DisplayRollStats,
    frame_timestamps: GpuTimestamps,
    /// Метки GPU стадий шага видео (свой пул, чтобы не мешать меткам кадра экрана).
    step_gpu_timer: step_gpu_timer::StepGpuTimer,
    /// Рендер UI поверх видоискателя: создаётся лениво при первом кадре с установленным источником.
    ui: UiPass,
    /// Цветовые приборы (14h): объекты GPU создаются по запросу экрана МЕЖДУ кадрами и уходят вместе с ним.
    scopes: ScopePass,
    /// Удержанный кадр и зеркало живого изображения (сессия 13).
    view: held::ViewState,
    /// Единая видеоцепочка 16b (ленивая: None и 0 байт VRAM пока не запущена видеопроба/запись).
    video_chain: video_chain::VideoChainController,
    /// Активный цветовой профиль видео и настройки экранного `View Assist` / `VA6`.
    screen_view: super::video_color_view::ScreenViewState,
    context: GpuContext,
}

impl CameraPipelines {
    /// Создаёт объекты под формат цели. Слотов ISP — столько же, сколько кадров в полёте у кольца
    /// (`frame_slots` из конфига заменяется: слот ISP обязан совпадать со слотом кольца кадров).
    #[allow(clippy::too_many_arguments, reason = "собирает все проходы показа одной поверхности")]
    pub fn new(
        context: &GpuContext,
        target: &DisplayTargetInfo,
        isp_config: &ViewfinderIspConfig,
        initial_mosaic_path: ViewfinderMosaicPath,
        denoise_runtime: ViewfinderDenoiseRuntime,
        initial_denoise_reset: Option<denoise_model::MemoryResetCause>,
        ui_config: &UiOverlayConfig,
        scopes_config: &ScopesConfig,
        time: SharedTimeSource,
    ) -> Result<Self, CameraPipelinesError> {
        let (target_format, frames_in_flight) = (target.format, target.frames_in_flight);
        let isp_config = ViewfinderIspConfig {
            frame_slots: frames_in_flight,
            ..*isp_config
        };
        Ok(Self {
            preview: RawMosaicPreview::new(context, target_format, frames_in_flight)?,
            isp: ViewfinderIsp::new(context, &isp_config)?,
            mosaic_path: mosaic_path::MosaicPathState::new(
                context,
                &isp_config,
                initial_mosaic_path,
                denoise_runtime,
                initial_denoise_reset,
                time,
            )?,
            compositor: ImageCompositor::new(context, target_format, frames_in_flight)?,
            pip_compositor: None,
            target_format,
            frames_in_flight,
            staged_pip: None,
            pip_composed_in_last_frame: false,
            display_roll: display_roll::DisplayRollStats::default(),
            frame_timestamps: GpuTimestamps::new(context, frames_in_flight, &FRAME_POINTS)?,
            step_gpu_timer: step_gpu_timer::StepGpuTimer::new(context, frames_in_flight)?,
            ui: UiPass::new(context, target, ui_config),
            scopes: ScopePass::new(context, frames_in_flight, scopes_config),
            view: held::ViewState::default(),
            video_chain: video_chain::VideoChainController::default(),
            screen_view: super::video_color_view::ScreenViewState::default(),
            context: context.clone(),
        })
    }

    /// Активирует единую видеоцепочку `16b` (`VideoCrop` + `DenoiseContext::Video*` + `VideoFastIsp`).
    pub(in crate::vulkan_backend::camera) fn activate_video_chain(
        &mut self,
        frame_slots: usize,
        spec: video_chain::VideoChainSpec,
        color_mode: crate::viewfinder::VideoProbeColorMode,
        encoder_write: crate::config::EncoderWritePolicy,
        preview_scale: isp_vulkan::video::VideoPreviewScale,
    ) -> Result<(), ViewfinderError> {
        self.video_chain
            .activate(&self.context, frame_slots, spec, encoder_write, preview_scale)?;
        self.mosaic_path.set_denoise_context(spec.denoise_context());
        self.mosaic_path
            .set_denoise_grid_change_policy(spec.grid_change_policy());
        // Новая цепочка — новый поток кадров (другой файл, поле обработки, запас стабилизатора): память прежней в неё
        // не переносится. Переносит память только смена плана зума ВНУТРИ работающей цепочки.
        self.mosaic_path.restart_denoise_memory_for_new_chain();
        self.screen_view.active_video_color = Some(color_mode);
        Ok(())
    }

    /// Деактивирует единую видеоцепочку `16b`, освобождает её GPU-память и возвращает контекст видоискателя.
    pub(in crate::vulkan_backend::camera) fn deactivate_video_chain(&mut self) {
        self.video_chain.deactivate();
        self.screen_view.active_video_color = None;
        self.mosaic_path
            .set_denoise_context(denoise_model::DenoiseContext::Viewfinder);
        self.mosaic_path
            .set_denoise_grid_change_policy(denoise_vulkan::GridChangePolicy::RestartMemory);
    }

    /// Выводит видеоцепочку из работы, когда GPU не освободился и её объекты уничтожить нельзя: они остаются в учтённой
    /// утечке, а видоискатель возвращается к обычному ISP (контекст шумодава `Viewfinder`, цветовой режим экрана снят).
    /// Без этого цепочка оставалась «активной» без взвода, и каждый кадр видоискателя шёл через неё и отказывал.
    /// `true` — цепочка была активна и ушла в утечку (её надо записать в диагностику).
    pub(in crate::vulkan_backend::camera) fn retire_video_chain_leaking(&mut self) -> bool {
        let leaked = self.video_chain.retire_leaking_gpu_objects();
        self.screen_view.active_video_color = None;
        self.mosaic_path
            .set_denoise_context(denoise_model::DenoiseContext::Viewfinder);
        self.mosaic_path
            .set_denoise_grid_change_policy(denoise_vulkan::GridChangePolicy::RestartMemory);
        leaked
    }

    /// Переключает режим экранного `View Assist` без пересоздания видеоцепочки.
    pub(in crate::vulkan_backend::camera) fn set_video_view_assist(
        &mut self,
        mode: crate::viewfinder::VideoViewAssistMode,
    ) {
        self.screen_view.view_assist = mode;
    }

    /// Текущая телеметрия единой видеоцепочки `16b`.
    pub(in crate::vulkan_backend::camera) fn video_chain_telemetry(&self) -> video_chain::VideoChainTelemetry {
        self.video_chain.telemetry()
    }

    /// Последний поворот показа, реально отданный компоновщику, и пропуски по `Dual-Cam`.
    pub(in crate::vulkan_backend::camera) fn display_roll_stats(&self) -> &display_roll::DisplayRollStats {
        &self.display_roll
    }

    /// Источник гироскопа/гравитации и профиль движения устройства для живой стабилизации видео.
    pub(in crate::vulkan_backend::camera) fn motion_source_and_profile(
        &self,
    ) -> (
        Option<std::sync::Arc<dyn shell_contract::motion::MotionSource>>,
        Option<std::sync::Arc<camera_motion::DeviceMotionProfile>>,
    ) {
        (self.mosaic_path.motion_source(), self.mosaic_path.motion_profile())
    }

    /// Синхронизирует живые ресурсы шумодава, политики и гироскопа с действующими настройками.
    pub fn sync_denoise_mode(
        &mut self,
        mode: ViewfinderDenoiseMode,
        alignment: ViewfinderDenoiseAlignment,
        policy: ViewfinderDenoisePolicy,
        strength: crate::config::DenoiseStrength,
    ) {
        self.mosaic_path.sync_denoise_mode(mode, alignment, policy, strength);
    }

    /// Обновляет сводку глубоких теней для авто-политики из готовой статистики кадра.
    pub fn note_denoise_awb_statistics(
        &mut self,
        statistics: &isp_model::statistics::AwbStatistics,
        luminance: isp_model::exposure::LuminanceWeights,
    ) {
        self.mosaic_path.note_denoise_awb_statistics(statistics, luminance);
    }

    /// Включает или продлевает временный bypass видоискателя при быстрой серии фото (`StillBurst`).
    pub fn notify_still_burst_bypass(&mut self) {
        self.mosaic_path.notify_still_burst_bypass();
    }

    /// Кольцо живой подписки гироскопа видоискателя (`None`, если шумодав выключен или датчик не запущен).
    pub fn denoise_gyro_ring(&self) -> Option<std::sync::Arc<shell_contract::motion::MotionRing>> {
        self.mosaic_path.denoise_gyro_ring()
    }

    /// Передаёт внешнее общее кольцо гироскопа шумодаву видоискателя.
    pub(in crate::vulkan_backend::camera) fn set_external_gyro_ring(
        &mut self,
        ring: Option<std::sync::Arc<shell_contract::motion::MotionRing>>,
    ) {
        self.mosaic_path.set_external_gyro_ring(ring);
    }

    /// Готовит политику, движение и факты шумодава до записи командного буфера кадра.
    #[allow(
        clippy::too_many_arguments,
        reason = "готовит политику, движение и факты шумодава до записи кадра"
    )]
    pub fn prepare_denoise_frame(
        &mut self,
        geometry: ViewfinderGeometry,
        preview_plan: Option<&PreviewGridPlan>,
        stream_gen: StreamGeneration,
        passport: &camera_contract::frame_passport::RawFramePassport,
        mode: ViewfinderDenoiseMode,
        alignment: ViewfinderDenoiseAlignment,
        policy: ViewfinderDenoisePolicy,
    ) {
        self.mosaic_path
            .prepare_denoise_frame(geometry, preview_plan, stream_gen, passport, mode, alignment, policy);
    }

    /// Фиксирует успешный сабмит кадра для шумодава и опорной пирамиды.
    pub(in crate::vulkan_backend::camera) fn finish_denoise_submitted(
        &mut self,
        slot: usize,
        stats: &mut DenoiseStats,
        wish: viewfinder_denoise::DenoiseFactsWish,
    ) -> Option<viewfinder_denoise::SubmittedDenoise> {
        self.mosaic_path.finish_denoise_submitted(slot, stats, wish)
    }

    /// Сообщает шумодаву о жизненном сбросе (выход из фона / потеря поверхности).
    pub fn note_denoise_lifecycle_reset(&mut self, cause: denoise_model::MemoryResetCause) {
        self.mosaic_path.note_denoise_lifecycle_reset(cause);
    }

    /// Начало RAW-сцены (E99): шумодав начинает память заново перед ближайшим подготовленным кадром.
    pub(in crate::vulkan_backend::camera) fn note_denoise_scene_start(&mut self) {
        self.mosaic_path.note_denoise_scene_start();
    }

    /// Память GPU, удерживаемая шумодавом и пирамидами совмещения, байт.
    pub fn denoise_memory_bytes(&self) -> (u64, u64) {
        self.mosaic_path.denoise_memory_bytes()
    }

    /// Пересоздаёт то, что зависит от формата цели (мозаика, компоновщик и рендер UI). Вызывающий уже
    /// дождался сабмитов цели. ISP от формата цели не зависит и живёт дальше (его изображение тоже).
    /// Рендер UI не создаётся заново сразу: он поднимется на первом кадре, если источник установлен.
    pub fn rebuild_for_format(&mut self, target: &DisplayTargetInfo) -> Result<(), GpuError> {
        // Число слотов ресурсов проходов (показ + шаги видео) задано при создании и с форматом не меняется.
        self.preview = RawMosaicPreview::new(&self.context, target.format, self.frames_in_flight)?;
        self.compositor = ImageCompositor::new(&self.context, target.format, self.frames_in_flight)?;
        self.pip_compositor = None;
        self.target_format = target.format;
        self.ui.reset_for_format(target);
        self.scopes.reset_for_format();
        Ok(())
    }

    /// ISP видоискателя (только чтение: изображение, readback в тестах).
    pub fn isp(&self) -> &ViewfinderIsp {
        &self.isp
    }

    /// Передний проход видоискателя, если он поднят (`CleanedMosaic`).
    #[allow(dead_code)]
    pub fn front_pass(&self) -> Option<&ViewfinderFrontPass> {
        self.mosaic_path.front_pass()
    }

    /// Итоги слота: вызывать для КАЖДОГО слота, выданного кольцом (его fence пройден). Заодно ISP
    /// уничтожает выведенные из обращения объекты. Никогда не ждёт GPU.
    pub fn collect_slot(&mut self, slot: usize, denoise_stats: &mut DenoiseStats) -> SlotCollection {
        // Слот собран: приборы освобождают его у своих наборов и уничтожают выведенные, которые больше никто не читает.
        self.scopes.collect_slot(slot);
        let isp_result = self.isp.collect(slot);
        let mut isp = self.mosaic_path.collect_slot(slot, isp_result, denoise_stats);
        if let Err(error) = self.video_chain.collect_slot(slot)
            && isp.is_ok()
        {
            isp = Err(error);
        }
        let compositor = match (
            self.compositor.release_slot_after_fence(slot),
            self.pip_compositor
                .as_ref()
                .map(|pip| pip.release_slot_after_fence(slot))
                .transpose(),
        ) {
            (Ok(()), Ok(_)) => Ok(()),
            (Err(err), _) | (_, Err(err)) => Err(err),
        };
        SlotCollection {
            isp,
            frame: self.frame_timestamps.try_collect(slot),
            // Набор дескрипторов компоновщика этого слота снова можно переписывать (новое изображение
            // видоискателя после смены размера): fence слота пройден.
            compositor,
            ui: self.ui.release_slot_after_fence(slot),
            step_gpu: self.step_gpu_timer.collect(slot),
        }
    }

    /// Начало записи шага видео: метки GPU стадий шага (см. `step_gpu_timer`).
    pub(in crate::vulkan_backend::camera) fn begin_step_gpu_timing(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
    ) {
        self.step_gpu_timer.begin(command_buffer, slot);
    }

    /// Метка стадии шага (вне шага — ничего).
    pub(in crate::vulkan_backend::camera) fn mark_step_gpu_stage(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        stage: step_gpu_timer::StepGpuStage,
    ) {
        self.step_gpu_timer.mark(command_buffer, slot, stage);
    }

    /// Запись шага закончена: метки больше не пишутся.
    pub(in crate::vulkan_backend::camera) fn end_step_gpu_timing(&mut self) {
        self.step_gpu_timer.end();
    }

    /// Записанный кадр слота `slot` НЕ отправлен (сбой сабмита после успешной записи): части, которые помнят
    /// записанную, но не выполненную работу (загрузки картинок UI, 14g, передний проход мозаики), её забывают.
    /// Сам слот освобождается обычным `collect_slot`, когда кольцо выдаст его снова.
    pub fn note_frame_not_submitted(&mut self, slot: usize) -> Result<(), ui_render_vulkan::UiRenderError> {
        self.mosaic_path.note_frame_not_submitted(slot);
        self.video_chain.note_frame_not_submitted(slot);
        self.scopes.frame_not_submitted(slot);
        self.ui.frame_not_submitted(slot)
    }

    /// Поток ушёл (смена камеры / остановка): протухшая очищенная мозаика больше не может читаться.
    pub fn note_stream_inactive(&mut self) {
        self.mosaic_path.note_stream_inactive();
    }

    /// Записывает новый кадр (см. порядок в описании модуля). Никогда не оставляет командный буфер
    /// «на полпути»: отказ ISP или компоновщика заменяется чёрным, приём/возврат кадра записаны всегда.
    /// `extra_reader` (`None` — читателя нет) читает тот же кадр после ISP; с ним отрезок
    /// `frame_isp_span` диагностики включает и его работу.
    pub fn record_new_frame(
        &mut self,
        frame: &FrameTarget,
        input: &NewIspFrame<'_>,
        extra_reader: Option<&mut dyn AcquiredSourceReader>,
        release_displayed: Option<MosaicSource>,
        placement: EffectivePlacement,
    ) -> IspFrameRecording {
        let mut timing_failures = self.start_frame_timing(frame);
        let isp = self.record_isp_pass(&frame.isp_target(), input, extra_reader, release_displayed);
        timing_failures += self.point(frame, FRAME_POINT_ISP_DONE, TimestampStage::ComputeShaderDone);
        if isp.is_ok() {
            // Приборы читают изображение, которое сейчас ляжет на экран (решение 190: тот же командный буфер).
            // Их время входит в отрезок «компоновка» диагностики; своё время GPU у приборов есть в `scopes.gpu_time`.
            self.record_scopes_for_new_frame(frame, input);
        }
        let screen = match (&isp, input.show) {
            (Ok(()), ShowFrameAs::Live) => self.compose_or_black(frame, placement),
            // Скрытый кадр или переход: изображение ISP записано (статистика посчитана), а на экран идёт
            // удержанный последний кадр (или чёрный, если держать нечего — холодный старт).
            (_, ShowFrameAs::Held { magnification }) => self.compose_held_or_black(frame, placement, magnification),
            // Отказ ISP при удержании не должен давать чёрный: удержанный кадр остаётся на экране.
            (Err(_), ShowFrameAs::Live) if self.view.held.is_some() => {
                self.compose_held_or_black(frame, placement, 1.0)
            }
            (Ok(()), ShowFrameAs::Black) | (Err(_), ShowFrameAs::Live | ShowFrameAs::Black) => self.black(frame, None),
        };
        let _ = self.staged_pip.take();
        timing_failures += self.point(frame, FRAME_POINT_COMPOSE_DONE, TimestampStage::AllCommandsDone);
        IspFrameRecording {
            isp,
            screen,
            timing_failures,
        }
    }

    /// Нового кадра нет: экран собирается из прежнего изображения видоискателя (без ISP и без
    /// импорта). Прежний кадр мозаики, если он ещё на руках, возвращается этим сабмитом.
    /// То же, что [`Self::record_recompose`], но с явным решением, что положить на экран (живое, удержанное
    /// или чёрное): так машина непрерывности ведёт кадры без нового кадра камеры.
    pub fn record_recompose_as(
        &mut self,
        frame: &FrameTarget,
        release_displayed: Option<MosaicSource>,
        placement: EffectivePlacement,
        show: ShowFrameAs,
    ) -> IspFrameRecording {
        let mut timing_failures = self.start_frame_timing(frame);
        if let Some(displayed) = release_displayed {
            displayed.record_release_for(&self.context, frame.command_buffer, ConsumerStage::Fragment);
        }
        let screen = match show {
            ShowFrameAs::Live => self.compose_or_black(frame, placement),
            ShowFrameAs::Held { magnification } => self.compose_held_or_black(frame, placement, magnification),
            ShowFrameAs::Black => self.black(frame, None),
        };
        let _ = self.staged_pip.take();
        timing_failures += self.point(frame, FRAME_POINT_COMPOSE_DONE, TimestampStage::AllCommandsDone);
        IspFrameRecording {
            isp: Ok(()),
            screen,
            timing_failures,
        }
    }

    /// Кадр без изображения видоискателя (камера закрыта, потока нет, кадра ещё не было): чёрная цель.
    /// Нужен, чтобы UI рисовался поверх чёрного (экран камеры не пропадает без кадра, сессия 12): метки
    /// времени пишутся здесь, потому что проходу UI нужна их точка «UI готов».
    ///
    /// Чёрная цель проверяется до записи, поэтому при `Err` командный буфер чист (как у мозаики). Метка
    /// «начало» ставится уже после очистки: цифра `frame_total` чуть меньше настоящей, зато без очистки
    /// ничего не записано.
    pub fn record_black_frame(
        &mut self,
        frame: &FrameTarget,
        release_displayed: Option<MosaicSource>,
    ) -> Result<IspFrameRecording, GpuError> {
        self.preview
            .record_black(frame.command_buffer, frame.pattern_target, release_displayed)?;
        let mut timing_failures = self.start_frame_timing(frame);
        timing_failures += self.point(frame, FRAME_POINT_COMPOSE_DONE, TimestampStage::AllCommandsDone);
        Ok(IspFrameRecording {
            isp: Ok(()),
            screen: ScreenContent::Black { compose_failure: None },
            timing_failures,
        })
    }

    /// Сброс меток слота и точка начала; возвращает число отказов.
    fn start_frame_timing(&mut self, frame: &FrameTarget) -> u64 {
        match self
            .frame_timestamps
            .record_reset(frame.command_buffer, frame.ring_slot)
        {
            Ok(()) => self.point(frame, FRAME_POINT_START, TimestampStage::AllCommandsDone),
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "сброс меток кадра видоискателя не записан");
                1
            }
        }
    }

    /// Точка метки; 1 — если не записана (замер кадра пропадёт, кадр — нет).
    fn point(&mut self, frame: &FrameTarget, point: usize, stage: TimestampStage) -> u64 {
        match self
            .frame_timestamps
            .record_point(frame.command_buffer, frame.ring_slot, point, stage)
        {
            Ok(()) => 0,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, point, "метка кадра видоискателя не записана");
                1
            }
        }
    }

    /// Компоновка изображения видоискателя на экран; отказ — чёрный с причиной.
    fn compose_or_black(&mut self, frame: &FrameTarget, placement: EffectivePlacement) -> ScreenContent {
        match self.compose(frame, placement) {
            Ok(destination) => ScreenContent::Viewfinder { destination },
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "компоновка видоискателя не записана: чёрный кадр");
                self.black(frame, Some(error.to_string()))
            }
        }
    }

    /// Раскладка считается здесь ОДИН раз на кадр; возвращённый прямоугольник идёт и в компоновщик, и (через
    /// [`ScreenContent::Viewfinder`]) в фон стекла UI.
    fn compose(&mut self, frame: &FrameTarget, placement: EffectivePlacement) -> Result<LogicalRect, GpuError> {
        let (source, window) = if let Some(video_source) = self.video_chain.live_display_source() {
            video_source
        } else {
            match (self.isp.image(), self.live_window()) {
                (Some(image), Some(window)) => (image.sampled_view(), window),
                _ => {
                    return Err(GpuError::InvalidState {
                        what: "изображения видоискателя ещё нет".to_owned(),
                    });
                }
            }
        };
        self.compose_windowed(frame, source, window, placement)
    }

    /// Компоновка целой готовой картинки `source` по действующему месту (тесты на offscreen-цели).
    #[cfg(test)]
    fn compose_view(
        &mut self,
        frame: &FrameTarget,
        source: SampledImageView,
        placement: EffectivePlacement,
    ) -> Result<LogicalRect, GpuError> {
        self.compose_windowed(frame, source, SourceWindow::full(source.extent), placement)
    }

    /// Компоновка окна `window` картинки `source`. Прямоугольник на экране считается по РАЗМЕРУ СОДЕРЖИМОГО
    /// (не картинки: у картинки постоянной ёмкости она больше) и не зависит от увеличения и зеркала.
    fn compose_windowed(
        &mut self,
        frame: &FrameTarget,
        source: SampledImageView,
        window: SourceWindow,
        placement: EffectivePlacement,
    ) -> Result<LogicalRect, GpuError> {
        let content = window.upright_content();
        let destination = viewfinder_layout(
            frame,
            PlaneSize {
                width: content.width,
                height: content.height,
            },
            placement,
        )?;
        let view = self
            .screen_view
            .composite_view_options(self.video_chain.is_active(), frame.display_color_space);
        if let Some(staged) = self.staged_pip.take() {
            if self.pip_compositor.is_none() {
                self.pip_compositor = Some(gpu_vulkan::pip_compositor::PipCompositor::new(
                    &self.context,
                    self.target_format,
                    self.frames_in_flight,
                )?);
            }
            // Двухслойная композиция поворот показа не поддерживает: снимаем его и считаем пропуск (см. `display_roll`).
            let window = self.display_roll.window_for_pip(window);
            pip_pass::record_display_pip(
                &mut self.pip_compositor,
                frame,
                destination,
                source,
                window,
                staged,
                &view,
            )?;
            self.display_roll.note_composed_without_roll();
            self.pip_composed_in_last_frame = true;
            return Ok(destination);
        }
        self.pip_composed_in_last_frame = false;
        self.compositor.record_windowed_with_view(
            frame.command_buffer,
            frame.pattern_target,
            &CompositeRequest {
                source,
                transform: frame.transform,
                destination,
                background: BackgroundColor::BLACK,
                frame_slot: frame.ring_slot,
            },
            &window,
            &view,
        )?;
        self.display_roll.note_composed(&window, destination);
        Ok(destination)
    }

    /// Ставит или сбрасывает оверлей PiP перед композицией экрана следующего кадра.
    pub(in crate::vulkan_backend::camera) fn stage_display_pip(&mut self, staged: Option<StagedDisplayPip>) {
        self.staged_pip = staged;
        self.pip_composed_in_last_frame = false;
    }

    /// Был ли последний записанный кадр экрана скомпонован через `PipCompositor`.
    pub(in crate::vulkan_backend::camera) fn take_pip_composed_flag(&mut self) -> bool {
        std::mem::replace(&mut self.pip_composed_in_last_frame, false)
    }

    /// Чёрный кадр (очистка цели). Отказ возможен только при нулевом размере цели — тогда цель
    /// не очищается вовсе (логируется); командный буфер остаётся корректным.
    fn black(&self, frame: &FrameTarget, compose_failure: Option<String>) -> ScreenContent {
        if let Err(error) = self
            .preview
            .record_black(frame.command_buffer, frame.pattern_target, None)
        {
            tracing::error!(target: LOG_TARGET, %error, "чёрный кадр не записан");
        }
        ScreenContent::Black { compose_failure }
    }
}

/// Логический размер цели кадра (физический размер с учётом поворота дисплея).
fn logical_size(frame: &FrameTarget) -> Result<PlaneSize, GpuError> {
    let target = frame.pattern_target;
    Ok(logical_target_size(
        PlaneSize {
            width: target.extent.width,
            height: target.extent.height,
        },
        frame.transform.quarter_turns()?,
    ))
}

/// Прямоугольник изображения видоискателя на логической цели кадра (по действующему месту).
fn viewfinder_layout(
    frame: &FrameTarget,
    image_size: PlaneSize,
    placement: EffectivePlacement,
) -> Result<LogicalRect, GpuError> {
    let logical = logical_size(frame)?;
    resolve_destination(image_size, logical, placement).ok_or_else(|| GpuError::InvalidArgument {
        what: format!("пустой прямоугольник видоискателя: {image_size:?} на {logical:?}"),
    })
}
