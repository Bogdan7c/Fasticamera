//! Копия картинки кодера в память процессора тем же сабмитом, что и сам кадр (только ПК, `sim-10`).
//!
//! Дочерний модуль цели кодера (читает её закрытые поля). Сама копия — [`crate::image_readback`]; здесь только то,
//! что требует ресурсов цели: картинка по номеру и буфер приёма на каждую картинку swapchain (одну картинку нельзя
//! получить снова, пока она не показана, поэтому буфера на картинку хватает).

use ash::vk;

use super::{AcquiredEncoderImage, VideoEncoderSurfaceTarget};
use crate::error::GpuError;
use crate::image_readback::{ImageBeforeCopy, ImageBytes};

impl VideoEncoderSurfaceTarget {
    /// Дописывает копию картинки `acquired` в командный буфер: ПОСЛЕ всего, что в неё пишет (компоновка, карточка,
    /// прямая запись ISP), и до отправки. Цель должна быть подключена с копиями
    /// ([`super::VideoEncoderTargetConfig::with_image_readback`]).
    pub fn record_image_readback(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
    ) -> Result<(), GpuError> {
        if !self.config.copies_images() {
            return Err(GpuError::InvalidState {
                what: "цель кодера подключена без копий картинок".to_owned(),
            });
        }
        let (extent, format) = (self.info.extent, self.info.format);
        let Some(resources) = self.resources.as_mut() else {
            return Err(GpuError::InvalidState {
                what: "VideoEncoderSurfaceTarget уже разобран".to_owned(),
            });
        };
        let index = acquired.image_index as usize;
        let (Some(&image), Some(readback)) = (resources.images.get(index), resources.readbacks.get_mut(index)) else {
            return Err(GpuError::InvalidState {
                what: format!("индекс картинки видеокодера {index} вне границ"),
            });
        };
        // Копия прошлого показа этой картинки, которую никто не забрал, устарела вместе с картинкой.
        readback.discard_pending();
        readback.record(
            &self.context,
            command_buffer,
            image,
            extent,
            format,
            ImageBeforeCopy::PresentReady,
        )
    }

    /// Забирает копию картинки `acquired` (`None` — не записывалась). Вызывать только после того, как GPU закончил
    /// сабмит с копией (кадр уже отдаётся кодеру).
    pub fn take_image_readback(&mut self, acquired: AcquiredEncoderImage) -> Option<Result<ImageBytes, GpuError>> {
        self.resources
            .as_mut()?
            .readbacks
            .get_mut(acquired.image_index as usize)?
            .take()
    }
}
