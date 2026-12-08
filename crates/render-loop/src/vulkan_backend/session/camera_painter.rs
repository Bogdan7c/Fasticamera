//! Сборка рисовальщика камеры при присоединении surface: объекты GPU под формат цели и сессия показа.
//! Вынесено из `session` без изменения поведения (владение цепочкой показа остаётся там).

use std::sync::Arc;

use gpu_vulkan::context::GpuContext;

use super::Painter;
use crate::backend::{AttachError, BackendError};
use crate::vulkan_backend::camera::{
    CameraPipelines, CameraSession, CameraSessionFailure, CameraSessionParts, HeadroomBenchParts, ViewfinderStats,
};
use crate::vulkan_backend::config::VulkanBackendConfig;

use super::CameraAttach;

/// Рисовальщик камеры: объекты GPU под формат цели и сессия показа. При отказе статистика
/// видоискателя возвращается владельцу (`camera.stats`), а цель уничтожит вызывающий.
pub(super) fn create_camera_painter(
    context: &GpuContext,
    config: &VulkanBackendConfig,
    info: &gpu_vulkan::swapchain::DisplayTargetInfo,
    camera: CameraAttach<'_>,
) -> Result<Painter, AttachError> {
    let mut denoise_runtime = camera.denoise_runtime;
    denoise_runtime.policy_config = config.viewfinder.denoise.policy_thresholds;
    let active_warp_slot = denoise_runtime.active_warp_slot.clone();
    let mut pipelines = CameraPipelines::new(
        context,
        info,
        &config.viewfinder.isp,
        camera.settings.mosaic_path,
        denoise_runtime,
        camera.initial_denoise_reset,
        &config.ui_overlay,
        &config.viewfinder.scopes,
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
    let stats = camera
        .stats
        .take()
        .unwrap_or_else(|| ViewfinderStats::new(camera.gpu_time_window_frames));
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
            statistics_every_n_frames: config.viewfinder.auto_exposure.statistics_every_n_frames,
            headroom: HeadroomBenchParts {
                config: config.viewfinder.headroom_bench,
                frame_slots: info.frames_in_flight,
                mode: headroom_mode,
            },
            tone: config.viewfinder.tone,
            look_model: Arc::new(config.viewfinder.look_model.clone()),
            continuity: config.viewfinder.continuity,
            unchanged_frame: config.unchanged_frame,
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
    Ok(Painter::Camera {
        pipelines: Box::new(pipelines),
        session: Box::new(session),
    })
}

impl super::AttachedDisplay {
    /// Подключает или отсоединяет приёмник видеопробы 06a у текущей сессии камеры.
    pub(in crate::vulkan_backend) fn apply_video_probe_command(
        &mut self,
        mode: crate::vulkan_backend::PresentationMode,
        command: crate::viewfinder::VideoProbeCommand,
    ) -> crate::viewfinder::VideoProbeCommandOutcome {
        let Some(chain) = self.chain.as_mut() else {
            return command.reject_without_display("цепочка показа уже освобождена");
        };
        let super::Painter::Camera { pipelines, session } = &mut chain.painter else {
            return command.unsupported();
        };
        match command {
            crate::viewfinder::VideoProbeCommand::Attach(request) => {
                let (presentation, held_surface) = mode.wrap_window(request.surface);
                let frame_slots = session.video_probe_frame_slots();
                match crate::vulkan_backend::camera::VulkanVideoEncoderSink::attach(
                    &self.context,
                    presentation,
                    held_surface,
                    request.extent,
                    request.color_mode,
                    frame_slots,
                ) {
                    Ok(sink) => session.attach_video_probe_sink(
                        pipelines,
                        sink,
                        request.chain_mode,
                        request.fps,
                        request.stab_margin_cells,
                        request.stabilization,
                    ),
                    Err(outcome) => outcome,
                }
            }
            crate::viewfinder::VideoProbeCommand::Detach => session.detach_video_probe(&mut chain.target, pipelines),
            crate::viewfinder::VideoProbeCommand::Pause => session.pause_video_probe(),
            crate::viewfinder::VideoProbeCommand::Resume { paused_offset_ns } => {
                session.resume_video_probe(paused_offset_ns)
            }
            crate::viewfinder::VideoProbeCommand::SetViewAssist(mode) => session.set_video_view_assist(pipelines, mode),
            crate::viewfinder::VideoProbeCommand::CaptureVideoStill(request) => {
                session.capture_video_still(pipelines, request)
            }
        }
    }

    /// Подключает тестовый приёмник видеопробы поверх настоящего показа камеры.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn install_video_probe_sink_for_test(
        &mut self,
        sink: Box<dyn crate::vulkan_backend::camera::VideoProbeSinkBackend>,
    ) -> crate::viewfinder::VideoProbeCommandOutcome {
        self.install_video_probe_sink_with_chain_for_test(
            sink,
            crate::viewfinder::VideoProbeChainMode::LegacyViewfinderUpscale,
            30,
            (0, 0),
        )
    }

    /// Подключает тестовый приёмник видеопробы с явным выбором режима цепочки 16b / 06a.
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn install_video_probe_sink_with_chain_for_test(
        &mut self,
        sink: Box<dyn crate::vulkan_backend::camera::VideoProbeSinkBackend>,
        chain_mode: crate::viewfinder::VideoProbeChainMode,
        fps: u32,
        stab_margin_cells: (u32, u32),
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
        session.attach_video_probe_sink(pipelines, sink, chain_mode, fps, stab_margin_cells, None)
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
}

#[cfg(feature = "test-support")]
impl crate::vulkan_backend::VulkanDisplayBackend {
    /// Подключает подставной приёмник видеопробы с заданным режимом цепочки (`16b` / `06a`) на ПК-стенде.
    pub fn install_video_probe_sink_with_chain_for_test(
        &mut self,
        sink: Box<dyn crate::vulkan_backend::camera::VideoProbeSinkBackend>,
        chain_mode: crate::viewfinder::VideoProbeChainMode,
        fps: u32,
        stab_margin_cells: (u32, u32),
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
        display.install_video_probe_sink_with_chain_for_test(sink, chain_mode, fps, stab_margin_cells)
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
