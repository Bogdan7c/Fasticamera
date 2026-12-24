//! Отдача готовых кадров записи приёмнику байтами (только ПК, `sim-12`).
//!
//! Приёмника называет окно поверхности кодера (`PlatformWindow::ready_frame_receiver`), один раз при подключении. Есть
//! приёмник — цель кодера владеет картинками сама (`VideoEncoderSurfaceTarget::attach_ready_frames`): тем же сабмитом,
//! что и кадр, картинка переводится в YUV, а на месте показа кадр уходит в [`ReadyFrameReceiver::accept`] арендой
//! буфера. Всё остальное (что и как рисуется в картинку, учёт, журнал) у приёмника кодера общее со swapchain.

use std::sync::Arc;

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAttachError, VideoEncoderColorMode, VideoEncoderError, VideoEncoderSurfaceTarget,
    VideoEncoderTargetConfig,
};
use shell_contract::ready_frame::{ReadyFrame, ReadyFrameReceiver, ReadyFrameRequest};
use shell_contract::surface::NativeSurface;

/// Связь приёмника кодера с получателем готовых кадров.
pub(super) struct ReadyFrameOutput {
    receiver: Arc<dyn ReadyFrameReceiver>,
    /// Что приёмник попросил при подключении; до отключения не меняется.
    request: ReadyFrameRequest,
}

impl ReadyFrameOutput {
    /// Спрашивает у окна поверхности, нужны ли ему готовые кадры (`None` — нет: всё как раньше, через swapchain).
    pub(super) fn of(window: Option<&NativeSurface>) -> Option<Self> {
        let receiver = window?.ready_frame_receiver()?;
        let request = receiver.request();
        Some(Self { receiver, request })
    }

    /// Цель со своими картинками под то, что попросил приёмник. Поверхность своей цели не нужна; при отказе она
    /// возвращается вместе с причиной, как у подключения swapchain.
    pub(super) fn attach_target(
        &self,
        context: &GpuContext,
        unused_presentation: PresentationSurface,
        extent: vk::Extent2D,
        color_mode: VideoEncoderColorMode,
        frame_slots: usize,
        config: VideoEncoderTargetConfig,
    ) -> Result<VideoEncoderSurfaceTarget, VideoEncoderAttachError> {
        VideoEncoderSurfaceTarget::attach_ready_frames(context, extent, color_mode, frame_slots, config, self.request)
            .map_err(|error| VideoEncoderAttachError {
                error,
                surface: unused_presentation,
            })
    }

    /// Отдаёт приёмнику кадр `acquired`, чей сабмит уже завершён. Ошибка — кадр не отдан (приёмнику ничего не ушло).
    pub(super) fn deliver(
        &self,
        target: &mut VideoEncoderSurfaceTarget,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        pts_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let memory = target.deliver_ready_frame(acquired)?;
        let extent = target.info().extent;
        self.receiver.accept(ReadyFrame {
            present_id,
            pts_ns,
            width: extent.width,
            height: extent.height,
            pixels: self.request.pixels,
            memory: Box::new(memory),
        });
        Ok(())
    }
}
