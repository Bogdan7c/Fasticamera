//! Связка `CameraSession` с контроллером измерительной пробы записи видео 06a.

use ash::vk;
use gpu_vulkan::swapchain::DisplayTarget;

use super::super::pipelines::video_chain::VideoChainSpec;
use super::super::video_probe::{PendingEncoderFrame, VideoProbeSinkBackend};
use super::{CameraPipelines, CameraSession, Content};
use crate::viewfinder::{VideoProbeChainMode, VideoProbeCommandOutcome, VideoStillRequest, VideoViewAssistMode};

impl CameraSession {
    /// Число слотов кольца кадров, под которое настроена сессия (для дескрипторов кодера).
    pub(in crate::vulkan_backend) fn video_probe_frame_slots(&self) -> usize {
        self.frame_slots
    }

    /// Подключает готовый приёмник видеопробы к сессии камеры (и при `UnifiedVideoIsp` поднимает `VideoFastIsp`).
    pub(in crate::vulkan_backend) fn attach_video_probe_sink(
        &mut self,
        pipelines: &mut CameraPipelines,
        sink: Box<dyn VideoProbeSinkBackend>,
        chain_mode: VideoProbeChainMode,
        fps: u32,
        stab_margin_cells: (u32, u32),
    ) -> VideoProbeCommandOutcome {
        if self.video_probe.is_attached() {
            let _ = sink.detach();
            return VideoProbeCommandOutcome::AlreadyAttached;
        }
        let chain_spec = match chain_mode {
            VideoProbeChainMode::UnifiedVideoIsp => {
                let extent = sink.target_extent();
                let spec = VideoChainSpec {
                    target_extent: vk::Extent2D {
                        width: extent.width,
                        height: extent.height,
                    },
                    fps: if fps == 0 { 30 } else { fps },
                    stab_margin_cells: vk::Extent2D {
                        width: stab_margin_cells.0,
                        height: stab_margin_cells.1,
                    },
                };
                if let Err(error) = pipelines.activate_video_chain(self.frame_slots, spec, sink.color_mode()) {
                    let _ = sink.detach();
                    return VideoProbeCommandOutcome::Rejected {
                        reason: format!("не удалось запустить видео-ISP 16b: {error}"),
                    };
                }
                Some(spec)
            }
            VideoProbeChainMode::LegacyViewfinderUpscale => None,
        };
        self.video_probe.attach_sink(sink, chain_spec, &mut self.viewfinder)
    }

    /// Отсоединяет приёмник видеопробы после ожидания текущих сабмитов показа и освобождает VRAM видео-ISP.
    pub(in crate::vulkan_backend) fn detach_video_probe(
        &mut self,
        display: &DisplayTarget,
        pipelines: &mut CameraPipelines,
    ) -> VideoProbeCommandOutcome {
        let outcome = self.video_probe.detach(display, &mut self.viewfinder);
        if outcome == VideoProbeCommandOutcome::Applied {
            pipelines.deactivate_video_chain();
        }
        outcome
    }

    /// Ставит отправку видеокадров в кодер на паузу без отсоединения swapchain.
    pub(in crate::vulkan_backend) fn pause_video_probe(&mut self) -> VideoProbeCommandOutcome {
        self.video_probe.pause(&mut self.viewfinder)
    }

    /// Снимает паузу видеозаписи, вычитая накопленный `paused_offset_ns` из меток кодера.
    pub(in crate::vulkan_backend) fn resume_video_probe(&mut self, paused_offset_ns: i64) -> VideoProbeCommandOutcome {
        self.video_probe.resume(paused_offset_ns, &mut self.viewfinder)
    }

    /// Переключает режим экранного `View Assist` (`FlatLog` ↔ `Rec709Preview`) на лету.
    pub(in crate::vulkan_backend) fn set_video_view_assist(
        &mut self,
        pipelines: &mut CameraPipelines,
        mode: VideoViewAssistMode,
    ) -> VideoProbeCommandOutcome {
        pipelines.set_video_view_assist(mode);
        self.unchanged.note_scene_changed();
        self.video_probe.set_view_assist(mode, &mut self.viewfinder)
    }

    /// Запускает съёмку фото во время видеозаписи из живого `VideoFastIsp`.
    pub(in crate::vulkan_backend) fn capture_video_still(
        &mut self,
        pipelines: &CameraPipelines,
        request: VideoStillRequest,
    ) -> VideoProbeCommandOutcome {
        self.video_probe.capture_video_still(&self.context, pipelines, request)
    }

    /// Если проба активна и в текущем кадре отработал ISP, записывает композицию на поверхность кодера.
    pub(super) fn try_record_video_probe(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        pipelines: &CameraPipelines,
        content: &Content,
        processed: bool,
    ) -> Option<PendingEncoderFrame> {
        let Content::IspNew { identity, .. } = content else {
            return None;
        };
        if !processed {
            self.video_probe.note_render_not_live(
                Some(identity.sensor_timestamp_nanos),
                Some(identity.sequence),
                &mut self.viewfinder,
            );
            return None;
        }
        self.video_probe.note_live_identity(*identity);
        self.video_probe
            .try_record_frame(command_buffer, slot, pipelines, *identity, &mut self.viewfinder)
    }

    /// Учитывает срыв сабмита до очереди для ожидающей записи кодера.
    pub(super) fn finish_video_probe_not_submitted(&mut self, pending: Option<PendingEncoderFrame>) {
        if let Some(pending) = pending {
            self.video_probe.on_submit_not_submitted(pending, &mut self.viewfinder);
        }
    }

    /// Отправляет записанный кадр кодера в `vkQueuePresentKHR` с `SENSOR_TIMESTAMP` после успешного сабмита.
    pub(super) fn finish_video_probe_submitted(&mut self, pending: Option<PendingEncoderFrame>) {
        if let Some(pending) = pending {
            self.video_probe.on_submit_succeeded(pending, &mut self.viewfinder);
        }
    }
}
