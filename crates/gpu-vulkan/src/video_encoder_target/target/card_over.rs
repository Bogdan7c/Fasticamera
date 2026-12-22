//! Карточка `Dual-Cam` PiP поверх основного кадра, который ISP уже записал в картинку кодера прямой записью.
//!
//! Дочерний модуль цели кодера (читает её закрытые поля). Основной кадр лежит в картинке после прямой записи ISP
//! (раскладка `PRESENT_SRC_KHR`); здесь картинка переводится в `COLOR_ATTACHMENT_OPTIMAL` с сохранением содержимого,
//! растровый проход с `loadOp = LOAD` рисует только карточку с рамкой и тенью (прямоугольник карточки и тени, остальные
//! пиксели не трогаются), и картинка возвращается в `PRESENT_SRC_KHR`. Никакой копии основного кадра нет.

use ash::vk;

use super::{VideoEncoderSurfaceTarget, record_image_barrier};
use crate::compositor::{BackgroundColor, CompositeViewOptions, LogicalRect};
use crate::error::GpuError;
use crate::pip_compositor::{PipCardStyle, PipCompositeRequest, PipCompositor, PipLayerSource};
use crate::test_pattern::{PatternTarget, SurfaceTransform};

impl VideoEncoderSurfaceTarget {
    /// Записывает карточку PiP (`pip` — слой окошка, `pip_card` — прямоугольник и оформление в пикселях картинки кодера)
    /// поверх основного кадра, уже записанного в картинку `acquired` прямой записью ISP.
    ///
    /// Вызывается ПОСЛЕ барьера записи ISP (`EncoderDirectImage::record_finish_compute_write`, раскладка
    /// `PRESENT_SRC_KHR`) и оставляет картинку готовой к показу в той же раскладке.
    pub fn record_pip_card_over(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: super::AcquiredEncoderImage,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        let Some(res) = self.resources.as_mut() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        let idx = acquired.image_index as usize;
        let (Some(&image), Some(view)) = (res.images.get(idx), res.views.get(idx)) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {idx} вне границ"),
            });
        };
        if !self.info.surface.direct_write.is_available() {
            return Err(GpuError::InvalidState {
                what: "карточка поверх кадра требует прямой записи в картинки кодера".to_owned(),
            });
        }
        if res.pip_compositor.is_none() {
            let slots = res.compositor.frame_slots();
            res.pip_compositor = Some(PipCompositor::new(&self.context, self.info.format, slots)?);
        }
        let pip_compositor = res.pip_compositor.as_mut().ok_or_else(|| GpuError::InvalidState {
            what: "PipCompositor не создан".to_owned(),
        })?;
        // Запись ISP (compute, `SHADER_STORAGE_WRITE`) должна быть видна растровому проходу, который и читает цель
        // (смешивание), и пишет в неё; содержимое сохраняется (старая раскладка — действительная).
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COMPUTE_SHADER,
            vk::AccessFlags2::SHADER_STORAGE_WRITE,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_READ | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::ImageLayout::PRESENT_SRC_KHR,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        );
        pip_compositor.record_card_over(
            command_buffer,
            PatternTarget {
                view: view.handle(),
                extent: self.info.extent,
            },
            &PipCompositeRequest {
                transform: SurfaceTransform::Identity,
                destination: LogicalRect::covering(self.info.extent),
                background: BackgroundColor::BLACK,
                frame_slot: acquired.frame_slot,
                // Основной слой шейдер карточки не читает; нужна лишь валидная привязка.
                base: pip,
                pip,
                pip_card,
                view: CompositeViewOptions::PASSTHROUGH,
            },
        )?;
        record_image_barrier(
            self.context.device(),
            command_buffer,
            image,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            super::PRESENT_TRANSITION_DST_STAGE,
            vk::AccessFlags2::NONE,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::PRESENT_SRC_KHR,
        );
        Ok(())
    }
}
