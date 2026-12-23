//! Сборка рисовальщика камеры при присоединении surface: объекты GPU под формат цели и сессия показа.
//! Вынесено из `session` без изменения поведения (владение цепочкой показа остаётся там).

use std::sync::Arc;

use gpu_vulkan::context::GpuContext;
use shell_contract::time_source::SharedTimeSource;

use super::Painter;
use crate::backend::{AttachError, BackendError};
use crate::vulkan_backend::camera::{
    CameraPipelines, CameraSession, CameraSessionFailure, CameraSessionParts, HeadroomBenchParts, ViewfinderStats,
};
use crate::vulkan_backend::config::VulkanBackendConfig;

use super::CameraAttach;
use crate::vulkan_backend::camera::video_path::encoder_attach::{AttachRequestFacts, EncoderSinkBuild};
use crate::vulkan_backend::camera::video_path::memory::{RememberedCommand, VideoPathMemory};
use crate::vulkan_backend::camera::video_path::step_ring::SlotPlan;
use crate::vulkan_backend::camera::video_path::switches::VideoPathSwitches;

/// Заново применяет память видеопути к новой сессии показа (отказ взвода — в лог: экран живёт без видеопути).
fn restore_video_path(session: &mut CameraSession, pipelines: &mut CameraPipelines, memory: VideoPathMemory) {
    let _applied = session.set_video_view_assist(pipelines, memory.view_assist());
    if let Some(spec) = memory.armed() {
        let outcome = session.arm_fresh_video_path(pipelines, spec);
        if outcome != crate::viewfinder::VideoProbeCommandOutcome::Applied {
            tracing::warn!(target: "fasticamera::render::video_path", ?outcome, "взвод видеопути не восстановлен после пересоздания");
        }
    }
}

/// Рисовальщик камеры: объекты GPU под формат цели и сессия показа. При отказе статистика
/// видоискателя возвращается владельцу (`camera.stats`), а цель уничтожит вызывающий.
pub(super) fn create_camera_painter(
    context: &GpuContext,
    config: &VulkanBackendConfig,
    info: &gpu_vulkan::swapchain::DisplayTargetInfo,
    camera: CameraAttach<'_>,
    time: SharedTimeSource,
) -> Result<Painter, AttachError> {
    let mut denoise_runtime = camera.denoise_runtime;
    denoise_runtime.policy_config = config.viewfinder.denoise.policy_thresholds;
    let active_warp_slot = denoise_runtime.active_warp_slot.clone();
    // Слоты ресурсов проходов: кольцо показа + шаги видео (D1), чтобы шаг не делил ресурсы со слотом показа.
    let slot_plan = SlotPlan::for_display(info.frames_in_flight);
    let pass_slots = gpu_vulkan::swapchain::DisplayTargetInfo {
        frames_in_flight: slot_plan.total(),
        ..*info
    };
    let mut pipelines = CameraPipelines::new(
        context,
        &pass_slots,
        &config.viewfinder.isp,
        camera.settings.mosaic_path,
        denoise_runtime,
        camera.initial_denoise_reset,
        &config.ui_overlay,
        &config.viewfinder.scopes,
        Arc::clone(&time),
    )
    .map_err(|error| {
        AttachError::SwapchainFailed(BackendError {
            operation: "create_camera_pipelines".to_owned(),
            reason: error.to_string(),
        })
    })?;
    pipelines.sync_denoise_mode(
        camera.settings.effective_denoise_mode(),
        camera.settings.denoise_alignment,
        camera.settings.effective_denoise_policy(),
        camera.settings.denoise_strength,
    );
    // Подписи прибора идут на доску в связке белой (решения 326, 327): та же дорога до сессии показа, что у упоров.
    pipelines.attach_scope_labels_board(camera.white_balance.links.scope_labels.clone());
    let mut stats = camera.stats.take().unwrap_or_else(|| {
        ViewfinderStats::new(camera.gpu_time_window_frames).with_path_timing(Arc::clone(camera.path_timing))
    });
    // Журнал: цепочка показа новая, номера показов начинаются заново (поколение растёт на всё время жизни бэкенда).
    stats.journal_mut().begin_swapchain();
    let headroom_mode = camera.settings.headroom;
    let mut session = CameraSession::new(
        context,
        CameraSessionParts {
            frames: Arc::clone(&camera.feed.frames),
            secondary_frames: camera.feed.secondary_frames.as_ref().map(Arc::clone),
            make_importer: &camera.feed.make_importer,
            isp_config: config.viewfinder.isp,
            history_capacity: config.camera_present_history_capacity,
            settings: camera.settings,
            viewfinder: stats,
            awb_feed: camera.awb_feed.clone(),
            white_balance: camera.white_balance.clone(),
            auto_exposure: camera.auto_exposure.clone(),
            headroom: HeadroomBenchParts {
                config: config.viewfinder.headroom_bench,
                frame_slots: slot_plan.total(),
                mode: headroom_mode,
            },
            tone: config.viewfinder.tone,
            look_model: Arc::new(config.viewfinder.look_model.clone()),
            continuity: config.viewfinder.continuity,
            unchanged_frame: config.unchanged_frame,
            slot_plan,
            display_facts: (info.display_color_space, info.logical_extent),
            video_path_switches: VideoPathSwitches::from_config(&config.video_path_ab, &config.video_steps),
            time,
            reference_frames: config.reference_frames.clone(),
        },
    )
    .map_err(|failure| {
        let CameraSessionFailure { error, viewfinder } = *failure;
        *camera.stats = Some(viewfinder);
        AttachError::SwapchainFailed(BackendError {
            operation: "create_camera_session".to_owned(),
            reason: error.to_string(),
        })
    })?;
    session.attach_active_warp_slot(active_warp_slot);
    // Темп пошагового прогона переживает пересоздание рисовальщика вместе с конфигом бэкенда.
    #[cfg(not(target_os = "android"))]
    session.follow_answer_schedule(config.answer_schedule.clone());
    #[cfg(not(target_os = "android"))]
    if let Some(replay) = config.white_replay.clone() {
        session.continue_scene(replay);
    }
    #[cfg(not(target_os = "android"))]
    if let Some(start) = config.material_start.clone() {
        session.follow_material_start(start);
    }
    // Пульт потока (если он уже выдан): шаги видео и кадры экрана будят поток событием «GPU закончил».
    if let Some(wake) = camera.feed.render_wake.clone() {
        session.set_encoder_attach_wake(wake.clone());
        session.attach_render_wake(wake);
    }
    // Взвод и `View Assist` переживают пересоздание рисовальщика: новая сессия получает их заново.
    restore_video_path(&mut session, &mut pipelines, camera.feed.video_memory);
    Ok(Painter::Camera {
        pipelines: Box::new(pipelines),
        session: Box::new(session),
    })
}

impl super::AttachedDisplay {
    /// Применяет команду видеопути к текущей сессии камеры и обновляет память взвода (`View Assist`, спецификация),
    /// которая переживает пересоздание рисовальщика.
    pub(in crate::vulkan_backend) fn apply_video_probe_command(
        &mut self,
        mode: crate::vulkan_backend::PresentationMode,
        command: crate::viewfinder::VideoProbeCommand,
        memory: &mut VideoPathMemory,
    ) -> crate::viewfinder::VideoProbeCommandOutcome {
        use crate::viewfinder::VideoProbeCommand;
        let remembered = match &command {
            VideoProbeCommand::Arm(spec) => RememberedCommand::Arm(*spec),
            VideoProbeCommand::Disarm => RememberedCommand::Disarm,
            VideoProbeCommand::SetViewAssist(view) => RememberedCommand::ViewAssist(*view),
            VideoProbeCommand::SetLiveOrientation(orientation) => RememberedCommand::LiveOrientation(*orientation),
            other => RememberedCommand::Other(other.kind()),
        };
        let Some(chain) = self.chain.as_mut() else {
            return command.reject_without_display("цепочка показа уже освобождена");
        };
        let super::Painter::Camera { pipelines, session } = &mut chain.painter else {
            return command.unsupported();
        };
        // Часы порта: от этого момента идёт срок хвоста стопа. Нечитаемые часы — это `None`, а не «нулевое время»:
        // ноль превратил бы срок в мгновенный таймаут. Команды, которым время нужно, обрабатывают отсутствие явно
        // (см. `CameraSession`).
        let now = self
            .time
            .monotonic()
            .inspect_err(
                |error| tracing::warn!(target: "fasticamera::render::video_path", %error, "часы порта не прочитались"),
            )
            .ok();
        let outcome = match command {
            VideoProbeCommand::Arm(spec) => session.arm_video_path(&chain.target, pipelines, spec),
            VideoProbeCommand::Disarm => session.disarm_video_path(now),
            VideoProbeCommand::AttachEncoder(request) => {
                let command_received_at = std::time::Instant::now();
                let spec = match session.check_encoder_request(&request) {
                    Ok(spec) => spec,
                    Err(outcome) => return outcome,
                };
                let (presentation, held_surface) = mode.wrap_encoder_surface(request.surface);
                // Цель строится на служебном потоке (swapchain 4K — сотни миллисекунд): поток рендера в это время
                // показывает видоискатель. Готовый приёмник устанавливает `poll_encoder_attach` на пробуждении.
                let context = self.context.clone();
                let lanes = session.video_encoder_lanes();
                let surface_policy = session.encoder_surface_policy();
                #[cfg(not(target_os = "android"))]
                let surface_policy = surface_policy.with_frame_sums(
                    self.frame_sums
                        .as_ref()
                        .map(crate::vulkan_backend::frame_sums::ScreenSums::sink),
                );
                let build: EncoderSinkBuild = Box::new(move || {
                    crate::vulkan_backend::camera::VulkanVideoEncoderSink::attach(
                        &context,
                        presentation,
                        held_surface,
                        spec.target_extent,
                        spec.color_mode,
                        lanes,
                        surface_policy,
                    )
                });
                session.begin_encoder_attach(
                    build,
                    AttachRequestFacts {
                        starts_at: request.starts_at,
                        file_orientation: request.file_orientation,
                    },
                    command_received_at,
                )
            }
            VideoProbeCommand::DetachEncoder { ends_at } => session.detach_video_encoder(ends_at, now),
            VideoProbeCommand::Pause { at } => session.pause_video_encoder(at),
            VideoProbeCommand::Resume { at, paused_offset } => session.resume_video_encoder(at, paused_offset),
            VideoProbeCommand::SetViewAssist(view) => session.set_video_view_assist(pipelines, view),
            VideoProbeCommand::SetLiveOrientation(orientation) => session.set_live_orientation(orientation),
            VideoProbeCommand::CaptureVideoStill(request) => session.capture_video_still(pipelines, request),
            VideoProbeCommand::SceneBoundary { request, from_sequence } => {
                session.arm_scene_boundary(request, from_sequence)
            }
            VideoProbeCommand::SceneFinished { request } => session.finish_scene(request),
        };
        memory.note(remembered, &outcome);
        outcome
    }

    /// Реальные часы не прочитались на тике: шаги видео этого тика отложены (кадры ждут в очереди), сбой учтён.
    pub(in crate::vulkan_backend) fn note_video_steps_clock_failure(&mut self) {
        if let Some(chain) = self.chain.as_mut()
            && let super::Painter::Camera { session, .. } = &mut chain.painter
        {
            session.note_video_clock_failure();
        }
    }

    /// Нужны ли шаги видео без показа: путь взведён на живой сессии камеры.
    pub(in crate::vulkan_backend) fn video_workload(&self) -> crate::viewfinder::VideoWorkload {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(super::Painter::Camera { session, .. }) => session.video_workload(),
            _ => crate::viewfinder::VideoWorkload::Idle,
        }
    }

    /// Есть ли у видеопути работа GPU, завершение которой надо заметить быстро.
    pub(in crate::vulkan_backend) fn video_gpu_watch(&self) -> crate::viewfinder::VideoGpuWatch {
        use crate::viewfinder::VideoGpuWatch;
        let Some(chain) = self.chain.as_ref() else {
            return VideoGpuWatch::NothingInFlight;
        };
        let super::Painter::Camera { session, .. } = &chain.painter else {
            return VideoGpuWatch::NothingInFlight;
        };
        match session.video_gpu_watch() {
            // Шагов в полёте нет, но показ кадра экрана ждёт конца GPU: его тоже надо заметить сразу.
            VideoGpuWatch::NothingInFlight if chain.target.has_pending_present() => {
                session.watch_for_gpu_work_in_flight()
            }
            watch => watch,
        }
    }

    /// Пульт потока выдан, когда сессия камеры уже живёт: запускает на ней ожидатель завершений GPU.
    pub(in crate::vulkan_backend) fn attach_render_wake(&mut self, wake: crate::thread::RenderWake) {
        if let Some(chain) = self.chain.as_mut()
            && let super::Painter::Camera { session, .. } = &mut chain.painter
        {
            session.set_encoder_attach_wake(wake.clone());
            session.attach_render_wake(wake);
        }
    }

    /// Шаги видео взведённого пути (каждый кадр камеры — свой сабмит), независимо от тика показа. Тот же вызов
    /// продвигает снятие взвода (`Disarm`) на один небольшой шаг: ничего не ждёт.
    pub(in crate::vulkan_backend) fn run_video_steps(&mut self, now: shell_contract::clock::MonotonicNanos) {
        // Показ экрана, ждавший готовности GPU, уходит на любом пробуждении (кадр камеры, событие GPU), а не только
        // на тике экрана.
        self.release_screen_present_between_frames();
        if let Some(chain) = self.chain.as_mut()
            && let super::Painter::Camera { pipelines, session } = &mut chain.painter
        {
            // Готовый приёмник кодера (построен на служебном потоке) устанавливается до шагов: первый же кадр после
            // установки идёт уже в файл.
            session.poll_encoder_attach(pipelines);
            session.run_video_steps(pipelines, now);
            session.progress_video_teardown(&chain.target, pipelines);
        }
    }

    /// Итоги команд видеопути, завершившихся после ответа (подключение кодера на служебном потоке).
    pub(in crate::vulkan_backend) fn drain_finished_video_commands(
        &mut self,
    ) -> Vec<crate::viewfinder::VideoProbeCommandRecord> {
        match self.chain.as_mut().map(|chain| &mut chain.painter) {
            Some(super::Painter::Camera { session, .. }) => session.drain_finished_video_commands(),
            _ => Vec::new(),
        }
    }

    /// Подключает тестовый приёмник кодера к взведённому видеопути (ПК-стенд без `ANativeWindow`).
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn attach_video_encoder_sink_for_test(
        &mut self,
        sink: Box<dyn crate::vulkan_backend::camera::VideoProbeSinkBackend>,
        starts_at: crate::viewfinder::RecordBoundary,
        file_orientation: video_stabilization::VideoOrientationHint,
    ) -> crate::viewfinder::VideoProbeCommandOutcome {
        let Some(chain) = self.chain.as_mut() else {
            let _ = sink.detach();
            return crate::viewfinder::VideoProbeCommandOutcome::Rejected {
                reason: "цепочка показа не присоединена".to_owned(),
            };
        };
        let super::Painter::Camera { pipelines, session } = &mut chain.painter else {
            let _ = sink.detach();
            return crate::viewfinder::VideoProbeCommandOutcome::Unsupported;
        };
        if session.armed_video_spec().is_none() {
            let _ = sink.detach();
            return crate::viewfinder::VideoProbeCommandOutcome::Rejected {
                reason: "видеопуть не взведён: сначала Arm".to_owned(),
            };
        }
        session.attach_video_encoder(pipelines, sink, starts_at, file_orientation)
    }

    /// Запускает подключение кодера на служебном потоке с подставным построением приёмника (вместо настоящей
    /// `Surface`): тот же путь, что у `AttachEncoder` (проверка запроса, служебный поток, опрос и установка на
    /// пробуждении), без создания swapchain. Ответ — `AttachInFlight` или отказ запроса.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn begin_encoder_attach_for_test(
        &mut self,
        build: EncoderSinkBuild,
        starts_at: crate::viewfinder::RecordBoundary,
        file_orientation: video_stabilization::VideoOrientationHint,
    ) -> crate::viewfinder::VideoProbeCommandOutcome {
        let Some(chain) = self.chain.as_mut() else {
            return crate::viewfinder::VideoProbeCommandOutcome::Rejected {
                reason: "цепочка показа не присоединена".to_owned(),
            };
        };
        let super::Painter::Camera { session, .. } = &mut chain.painter else {
            return crate::viewfinder::VideoProbeCommandOutcome::Unsupported;
        };
        if session.armed_video_spec().is_none() {
            return crate::viewfinder::VideoProbeCommandOutcome::Rejected {
                reason: "видеопуть не взведён: сначала Arm".to_owned(),
            };
        }
        session.begin_encoder_attach(
            build,
            AttachRequestFacts {
                starts_at,
                file_orientation,
            },
            std::time::Instant::now(),
        )
    }

    /// Читает выход единого видео-ISP `16b` (`VideoOutputImage`) для тестовой проверки паритета.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn read_video_output_image(
        &self,
    ) -> Result<Option<crate::vulkan_backend::ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(super::Painter::Camera { pipelines, .. }) => pipelines.read_video_output_picture(),
            _ => Ok(None),
        }
    }

    /// Построены ли у видеоцепочки двойники шейдеров со сводкой (тестовый шов: слой журнала выключен — их нет).
    /// `false` и при отсутствии цепочки.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn video_chain_has_tail_summary(&self) -> bool {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(super::Painter::Camera { pipelines, .. }) => pipelines.video_chain_has_tail_summary(),
            _ => false,
        }
    }

    /// Тестовый шов: снимает живой шумодав видоискателя посреди взвода (следующий кадр создаст новый).
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn retire_viewfinder_denoiser_for_tests(&mut self) {
        if let Some(super::Painter::Camera { pipelines, .. }) = self.chain.as_mut().map(|chain| &mut chain.painter) {
            pipelines.retire_viewfinder_denoiser_for_tests();
        }
    }
}

#[cfg(feature = "test-support")]
impl crate::vulkan_backend::VulkanDisplayBackend {
    /// Подключает подставной приёмник кодера к взведённому видеопути на ПК-стенде (вместо `AttachEncoder`,
    /// которому нужна настоящая `Surface`). Граница старта — `starts_at`, ориентация файла — `file_orientation`
    /// (ею замораживается «верх» стабилизатора).
    pub fn attach_video_encoder_sink_for_test(
        &mut self,
        sink: Box<dyn crate::vulkan_backend::camera::VideoProbeSinkBackend>,
        starts_at: crate::viewfinder::RecordBoundary,
        file_orientation: video_stabilization::VideoOrientationHint,
    ) -> crate::viewfinder::VideoProbeCommandOutcome {
        if self.camera_feed.is_none() {
            let _ = sink.detach();
            return crate::viewfinder::VideoProbeCommandOutcome::Unsupported;
        }
        let Some(display) = self.attached.as_mut() else {
            let _ = sink.detach();
            return crate::viewfinder::VideoProbeCommandOutcome::Rejected {
                reason: "surface показа не присоединена".to_owned(),
            };
        };
        display.attach_video_encoder_sink_for_test(sink, starts_at, file_orientation)
    }

    /// Запускает подключение кодера на служебном потоке с подставным построением приёмника (см. боевой путь
    /// `AttachEncoder`): `build` выполняется на служебном потоке, готовый приёмник устанавливается на ближайшем
    /// пробуждении потока (`run_video_steps`). Итог придёт в `drain_finished_video_probe_commands`.
    pub fn begin_encoder_attach_for_test(
        &mut self,
        build: impl FnOnce() -> Result<
            Box<dyn crate::vulkan_backend::camera::VideoProbeSinkBackend>,
            crate::viewfinder::VideoProbeCommandOutcome,
        > + Send
        + 'static,
        starts_at: crate::viewfinder::RecordBoundary,
        file_orientation: video_stabilization::VideoOrientationHint,
    ) -> crate::viewfinder::VideoProbeCommandOutcome {
        let Some(display) = self.attached.as_mut() else {
            return crate::viewfinder::VideoProbeCommandOutcome::Rejected {
                reason: "surface показа не присоединена".to_owned(),
            };
        };
        display.begin_encoder_attach_for_test(Box::new(build), starts_at, file_orientation)
    }

    /// Режим `View Assist`, которым компонуется экран текущей surface (`None` — нет рисовальщика камеры).
    pub fn screen_view_assist_for_test(&self) -> Option<crate::viewfinder::VideoViewAssistMode> {
        match self.attached.as_ref()?.chain.as_ref().map(|chain| &chain.painter) {
            Some(super::Painter::Camera { pipelines, .. }) => Some(pipelines.screen_view_assist()),
            _ => None,
        }
    }

    /// Тестовый шов: байты приёмных буферов эталонов; `None` — нет присоединённой сессии камеры.
    pub fn reference_buffer_bytes(&self) -> Option<u64> {
        let chain = self.attached.as_ref().and_then(|display| display.chain.as_ref())?;
        match &chain.painter {
            super::Painter::Camera { session, .. } => Some(session.reference_buffer_bytes()),
            super::Painter::TestPattern(_) => None,
        }
    }

    /// Тестовый шов: следующий кадр видео не записывается в книгу планов зума, и выдача берёт для него план соседа, как
    /// для кадра заполнителя или повтора. Одноразовый. Ошибка — нет присоединённой сессии камеры.
    pub fn leave_next_video_frame_out_of_plan_book(&mut self) -> Result<(), BackendError> {
        let session = self
            .attached
            .as_mut()
            .and_then(|display| display.chain.as_mut())
            .and_then(|chain| match &mut chain.painter {
                super::Painter::Camera { session, .. } => Some(session),
                super::Painter::TestPattern(_) => None,
            });
        match session {
            Some(session) => {
                session.leave_next_video_frame_out_of_plan_book();
                Ok(())
            }
            None => Err(BackendError {
                operation: "leave_next_video_frame_out_of_plan_book".to_owned(),
                reason: "нет присоединённой сессии камеры".to_owned(),
            }),
        }
    }

    /// Построены ли у видеоцепочки двойники шейдеров со сводкой журнала (тестовый шов; нет surface — `false`).
    pub fn video_chain_has_tail_summary(&self) -> bool {
        self.attached
            .as_ref()
            .is_some_and(|display| display.video_chain_has_tail_summary())
    }

    /// Снимает живой шумодав видоискателя посреди взвода, как смена размера кадра или снятие видеопамяти политикой
    /// (тестовый шов; следующий кадр создаст новый шумодав). Нет surface — ничего.
    pub fn retire_viewfinder_denoiser_for_tests(&mut self) {
        if let Some(display) = self.attached.as_mut() {
            display.retire_viewfinder_denoiser_for_tests();
        }
    }

    /// Читает выходную картинку единого видео-ISP (`VideoOutputImage`) на присоединённой surface.
    pub fn read_video_output_image(
        &self,
    ) -> Result<Option<crate::vulkan_backend::ViewfinderReadback>, gpu_vulkan::error::GpuError> {
        match self.attached.as_ref() {
            Some(display) => display.read_video_output_image(),
            None => Ok(None),
        }
    }
}

#[cfg(feature = "fault-injection")]
impl crate::vulkan_backend::VulkanDisplayBackend {
    /// Тестовый шов: ближайшее снятие видеопути считает, что GPU не освободился (ожидание сабмитов показа не удалось),
    /// хотя GPU свободен. Одноразовый. Ошибка — нет присоединённой сессии камеры.
    pub fn inject_gpu_busy_at_next_video_take_down(&mut self) -> Result<(), BackendError> {
        let session = self
            .attached
            .as_mut()
            .and_then(|display| display.chain.as_mut())
            .and_then(|chain| match &mut chain.painter {
                super::Painter::Camera { session, .. } => Some(session),
                super::Painter::TestPattern(_) => None,
            });
        match session {
            Some(session) => {
                session.inject_gpu_busy_at_next_take_down();
                Ok(())
            }
            None => Err(BackendError {
                operation: "inject_gpu_busy_at_next_video_take_down".to_owned(),
                reason: "нет присоединённой сессии камеры".to_owned(),
            }),
        }
    }
}
