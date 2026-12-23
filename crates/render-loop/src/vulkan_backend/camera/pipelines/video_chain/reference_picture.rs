//! Картинка цепочки как источник кадра-эталона (FR124).

use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::{StorageImage, StorageImagePreviousUse};

use super::VideoChainController;
use super::pictures::FullPicture;

impl VideoChainController {
    /// Полноразмерная картинка цепочки, если в ней лежит именно кадр `sequence` и она отдана на чтение.
    /// `None` — цепочки нет, шаг писал не в неё (прямая запись в кодер, превью) или кадр в ней другой.
    pub(in crate::vulkan_backend::camera) fn output_picture_of(&self, sequence: u64) -> Option<&StorageImage> {
        let active = self.active.as_ref()?;
        let live = active.pictures.live();
        let holds_frame =
            live.full == FullPicture::Latest && live.frame.is_some_and(|frame| frame.sequence == sequence);
        let output = active.isp.output_image();
        let readable = output.current_use() == StorageImagePreviousUse::SampledRead(ConsumerStage::Fragment);
        (holds_frame && readable).then(|| output.storage_image())
    }
}
