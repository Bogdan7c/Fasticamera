//! Цель со своими картинками (только ПК, `sim-12`): подключение без поверхности, перевод кадра и его отдача байтами.
//!
//! Дочерний модуль цели кодера (читает её закрытые поля). Всё, что пишет в картинку (компоновка, карточка, прямая
//! запись ISP, копия для сумм), — те же методы, что у swapchain; здесь только то, чего у swapchain нет.

use ash::vk;
use shell_contract::ready_frame::ReadyFrameRequest;

use super::{AcquiredEncoderImage, VideoEncoderSurfaceTarget, record_image_barrier};
use crate::context::GpuContext;
use crate::error::GpuError;
use crate::storage_image::SampledImageView;
use crate::swapchain::surface::PresentationSurface;
use crate::video_encoder_target::image_source::ImageSource;
use crate::video_encoder_target::own_images::{OWN_READY_LAYOUT, ReadyFrameLease};
use crate::video_encoder_target::own_resources::build_own_resources;
use crate::video_encoder_target::{VideoEncoderColorMode, VideoEncoderError, VideoEncoderTargetConfig};

impl VideoEncoderSurfaceTarget {
    /// Цель без поверхности: картинки свои, готовый кадр отдаётся байтами YUV в виде, названном в `request`.
    pub fn attach_ready_frames(
        context: &GpuContext,
        extent: vk::Extent2D,
        color_mode: VideoEncoderColorMode,
        frame_slots: usize,
        config: VideoEncoderTargetConfig,
        request: ReadyFrameRequest,
    ) -> Result<Self, VideoEncoderError> {
        if frame_slots == 0 {
            return Err(VideoEncoderError::Gpu(GpuError::InvalidArgument {
                what: "VideoEncoderSurfaceTarget без слотов".to_owned(),
            }));
        }
        let (resources, info) = build_own_resources(context, extent, color_mode, frame_slots, &config, request)?;
        Ok(Self {
            context: context.clone(),
            resources: Some(resources),
            presentation: Some(PresentationSurface::Headless),
            info,
            config,
            tainted: false,
        })
    }

    /// Дописывает перевод кадра `acquired` в YUV: ПОСЛЕ всего, что пишет в картинку, и тем же сабмитом.
    pub fn record_ready_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
    ) -> Result<(), GpuError> {
        let (format, extent) = (self.info.format, self.info.extent);
        let Some(res) = self.resources.as_mut() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        let index = acquired.image_index as usize;
        let (Some(&image), Some(view)) = (res.images.get(index), res.views.get(index)) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {index} вне границ"),
            });
        };
        let source = SampledImageView {
            view: view.handle(),
            extent,
            format,
        };
        let ImageSource::Own(own) = &mut res.source else {
            return Err(GpuError::InvalidState {
                what: "картинки swapchain не переводятся в готовый кадр".to_owned(),
            });
        };
        // Всё записанное в картинку раньше в этом буфере команд (проход, compute, копия) видно чтению шейдера.
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::ALL_COMMANDS,
            vk::AccessFlags2::MEMORY_WRITE,
            vk::PipelineStageFlags2::COMPUTE_SHADER,
            vk::AccessFlags2::SHADER_SAMPLED_READ,
            OWN_READY_LAYOUT,
            OWN_READY_LAYOUT,
        );
        own.record_conversion(command_buffer, acquired, source)
    }

    /// Отдаёт переведённый кадр и освобождает картинку. Звать только после завершения сабмита с переводом; порядок
    /// вызовов — порядок кадров у приёмника.
    pub fn deliver_ready_frame(
        &mut self,
        acquired: AcquiredEncoderImage,
    ) -> Result<ReadyFrameLease, VideoEncoderError> {
        match self.resources.as_mut().map(|res| &mut res.source) {
            Some(ImageSource::Own(own)) => Ok(own.deliver(acquired)?),
            Some(ImageSource::Swapchain(_)) => Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: "у цели со swapchain нет готовых кадров".to_owned(),
            })),
            None => Err(VideoEncoderError::Gpu(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            })),
        }
    }
}
