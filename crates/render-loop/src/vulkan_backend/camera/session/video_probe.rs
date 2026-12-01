//! Связка `CameraSession` с контроллером измерительной пробы записи видео 06a.

use ash::vk;
use gpu_vulkan::swapchain::DisplayTarget;

use super::super::video_probe::{PendingEncoderFrame, VideoProbeSinkBackend};
use super::{CameraPipelines, CameraSession, Content};
use crate::viewfinder::VideoProbeCommandOutcome;

impl CameraSession {
    /// Число слотов кольца кадров, под которое настроена сессия (для дескрипторов кодера).
    pub(in crate::vulkan_backend) fn video_probe_frame_slots(&self) -> usize {
        self.frame_slots
    }

    /// Подключает готовый приёмник видеопробы к сессии камеры.
    pub(in crate::vulkan_backend) fn attach_video_probe_sink(
        &mut self,
        sink: Box<dyn VideoProbeSinkBackend>,
    ) -> VideoProbeCommandOutcome {
        self.video_probe.attach_sink(sink, &mut self.viewfinder)
    }

    /// Отсоединяет приёмник видеопробы после ожидания текущих сабмитов показа.
    pub(in crate::vulkan_backend) fn detach_video_probe(
        &mut self,
        display: &DisplayTarget,
    ) -> VideoProbeCommandOutcome {
        self.video_probe.detach(display, &mut self.viewfinder)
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
