//! Выходное изображение видео-ISP [`VideoOutputImage`]: одна готовая 4K/1080p-картинка на кадр,
//! которую без второго прохода читают видеокодер (`VideoEncoderSurfaceTarget`) и превью экрана (`ImageCompositor`).

use ash::vk;
use gpu_vulkan::backdrop::{BackdropFrameNumber, BackdropSource, SubmissionSerial};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::{
    SampledImageView, StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImageFormat, StorageImagePreviousUse,
    StorageImageUsage,
};
use gpu_vulkan::swapchain::DisplayColorSpace;

/// Выходная картинка [`super::VideoFastIsp`] (по умолчанию `A2B10G10R10_UNORM`, 10 бит).
#[derive(Debug)]
pub struct VideoOutputImage {
    storage: StorageImage,
    content: vk::Extent2D,
    color_space: DisplayColorSpace,
    frame: BackdropFrameNumber,
    current_use: StorageImagePreviousUse,
}

impl VideoOutputImage {
    /// Выделяет устройство-локальную картинку под размер `extent`.
    pub(crate) fn new(
        context: &GpuContext,
        extent: vk::Extent2D,
        format_policy: StorageFormatPolicy,
    ) -> Result<Self, GpuError> {
        let storage = StorageImage::new(
            context,
            &StorageImageDesc {
                extent,
                format_policy,
                usage: StorageImageUsage::ComputeWriteSampledRead,
            },
        )?;
        Ok(Self {
            storage,
            content: extent,
            color_space: DisplayColorSpace::Srgb,
            frame: BackdropFrameNumber(0),
            current_use: StorageImagePreviousUse::NotUsedYet,
        })
    }

    /// Представление для чтения компоновщиком кодера и превью.
    pub fn sampled_view(&self) -> SampledImageView {
        self.storage.sampled_view()
    }

    /// Размер картинки, пиксели.
    pub fn extent(&self) -> vk::Extent2D {
        self.storage.extent()
    }

    /// Окно содержимого (вся выходная картинка `target_extent`).
    pub fn content_window(&self) -> SourceWindow {
        SourceWindow::of_content(self.content)
    }

    /// Подложка стекла UI из этого же кадра (без второго прохода ISP).
    pub fn backdrop_source(&self, written_by: SubmissionSerial) -> Result<BackdropSource, GpuError> {
        BackdropSource::publish(&self.storage, self.color_space, self.frame, written_by)
            .with_window(self.content_window())
    }

    /// Формат хранения пикселей.
    pub fn format(&self) -> StorageImageFormat {
        self.storage.format()
    }

    /// Размер выделенной памяти GPU, байт.
    pub fn size_bytes(&self) -> u64 {
        self.storage.size_bytes()
    }

    /// Прямая ссылка на `StorageImage` (для барьеров записи и тестового readback).
    pub fn storage_image(&self) -> &StorageImage {
        &self.storage
    }

    /// Последнее использование в порядке командного буфера.
    pub fn current_use(&self) -> StorageImagePreviousUse {
        self.current_use
    }

    pub(crate) fn mark_written(
        &mut self,
        frame: BackdropFrameNumber,
        color_space: DisplayColorSpace,
        now_used_as: StorageImagePreviousUse,
    ) {
        self.frame = frame;
        self.color_space = color_space;
        self.current_use = now_used_as;
    }

    pub(crate) fn reset_use(&mut self) {
        self.current_use = StorageImagePreviousUse::NotUsedYet;
    }
}
