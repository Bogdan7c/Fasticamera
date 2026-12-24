//! Копия картинки показа в память процессора тем же сабмитом, что и сам кадр (только ПК).
//!
//! # Зачем
//! Один путь копии на всех: снимок экрана (`sim-07`), суммы кадров пошагового прогона (`sim-10`) и будущая выгрузка
//! кадров (`sim-12`). Копия здесь отдельна от того, что с байтами делают: сумма, файл или снимок — дело вызывающего.
//!
//! # Что копируется
//! Картинка как есть: сырые байты формата картинки, без перевода цвета, строки плотно (без выравнивания). Годятся
//! только форматы по 4 байта на пиксель — все, что выбирают политики экрана и кодера.
//!
//! # Инварианты
//! * после команд картинка снова (или впервые) в раскладке готового кадра ([`ImageBeforeCopy`]): копия не меняет
//!   то, что с картинкой происходит дальше;
//! * читать копию можно только после завершения сабмита, в который она записана, — это гарантирует вызывающий;
//! * буфер приёма переживает копии и растёт под размер картинки; пока копия не прочитана, новая в него не пишется.

use ash::vk;

use crate::context::GpuContext;
use crate::error::GpuError;
use crate::host_buffer::{HostBuffer, HostBufferUsage};

/// Байт на пиксель у поддержанных форматов (8:8:8:8 и 10:10:10:2).
pub(crate) const BYTES_PER_PIXEL: u64 = 4;

/// В каком состоянии картинка перед копией.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageBeforeCopy {
    /// Только что рисовалась цветовым вложением (`COLOR_ATTACHMENT_OPTIMAL`), перехода в показ ещё не было.
    ColorAttachment,
    /// Уже переведена в показ (`PRESENT_SRC_KHR`); писать её мог и растровый проход, и compute.
    PresentReady,
    /// Своя картинка цели кодера (не показывается): записана и ждёт чтения шейдером (`SHADER_READ_ONLY_OPTIMAL`).
    ReadyForSampling,
}

impl ImageBeforeCopy {
    /// Раскладка, в которой картинка остаётся после копии.
    fn layout_after_copy(self) -> vk::ImageLayout {
        match self {
            Self::ColorAttachment | Self::PresentReady => vk::ImageLayout::PRESENT_SRC_KHR,
            Self::ReadyForSampling => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }
    }
}

/// Байты картинки, скопированные в память процессора.
#[derive(Clone, PartialEq, Eq)]
pub struct ImageBytes {
    /// Размер картинки в пикселях.
    pub extent: vk::Extent2D,
    /// Формат картинки: в нём и записаны байты.
    pub format: vk::Format,
    /// `width * height * 4` байт построчно, без выравнивания строк.
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for ImageBytes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Пиксели в отладочный вывод не идут: это мегабайты.
        formatter
            .debug_struct("ImageBytes")
            .field("extent", &self.extent)
            .field("format", &self.format)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// Один буфер приёма и копия, записанная в него и ещё не прочитанная.
#[derive(Default)]
pub(crate) struct ImageReadback {
    buffer: Option<HostBuffer>,
    pending: Option<(vk::Extent2D, vk::Format)>,
}

impl ImageReadback {
    /// Есть ли записанная и не прочитанная копия.
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Забывает записанную копию (сабмит с ней не принят).
    pub(crate) fn discard_pending(&mut self) {
        self.pending = None;
    }

    /// Дописывает копию `image` в командный буфер; картинка остаётся в раскладке готового кадра (`PRESENT_SRC_KHR`
    /// у показываемой). Непрочитанная прошлая копия и неподдержанный формат — ошибка, команд тогда не пишется.
    pub(crate) fn record(
        &mut self,
        context: &GpuContext,
        command_buffer: vk::CommandBuffer,
        image: vk::Image,
        extent: vk::Extent2D,
        format: vk::Format,
        before: ImageBeforeCopy,
    ) -> Result<(), GpuError> {
        if self.pending.is_some() {
            return Err(GpuError::InvalidState {
                what: "прошлая копия картинки ещё не прочитана".to_owned(),
            });
        }
        if !is_four_byte_format(format) {
            return Err(GpuError::InvalidArgument {
                what: format!("копия картинки: формат {format:?} не поддержан"),
            });
        }
        let buffer = receiving_buffer(&mut self.buffer, context, image_byte_length(extent))?;
        record_image_to_host_copy(context.device(), command_buffer, image, buffer, extent, before);
        self.pending = Some((extent, format));
        Ok(())
    }

    /// Читает записанную копию (`None` — копии нет). Вызывать только после завершения сабмита с ней.
    pub(crate) fn take(&mut self) -> Option<Result<ImageBytes, GpuError>> {
        let (extent, format) = self.pending.take()?;
        let read = || {
            let buffer = self.buffer.as_ref().ok_or_else(|| GpuError::InvalidState {
                what: "буфер копии картинки пропал до чтения".to_owned(),
            })?;
            let length = usize::try_from(image_byte_length(extent)).map_err(|_| GpuError::InvalidState {
                what: "копия картинки не помещается в адресное пространство".to_owned(),
            })?;
            Ok(ImageBytes {
                extent,
                format,
                bytes: buffer.read_bytes(0, length)?,
            })
        };
        Some(read())
    }
}

/// Длина копии картинки `extent`, байт.
pub(crate) fn image_byte_length(extent: vk::Extent2D) -> u64 {
    u64::from(extent.width) * u64::from(extent.height) * BYTES_PER_PIXEL
}

fn is_four_byte_format(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::R8G8B8A8_UNORM
            | vk::Format::R8G8B8A8_SRGB
            | vk::Format::B8G8R8A8_UNORM
            | vk::Format::B8G8R8A8_SRGB
            | vk::Format::A2B10G10R10_UNORM_PACK32
            | vk::Format::A2R10G10B10_UNORM_PACK32
    )
}

/// Буфер приёма нужного размера: старый переиспользуется, меньший заменяется. Приёмник копии (`TRANSFER_DST`) несёт
/// `ReadWriteStorage`; память кэшируемая — CPU читает мегабайты.
pub(crate) fn receiving_buffer<'slot>(
    slot: &'slot mut Option<HostBuffer>,
    context: &GpuContext,
    needed: u64,
) -> Result<&'slot HostBuffer, GpuError> {
    if slot.as_ref().is_some_and(|buffer| buffer.size_bytes() < needed) {
        *slot = None;
    }
    match slot {
        Some(buffer) => Ok(buffer),
        None => Ok(slot.insert(HostBuffer::new_for_cpu_reads(
            context,
            needed,
            HostBufferUsage::ReadWriteStorage,
        )?)),
    }
}

/// Записывает копию картинки в буфер и переход в раскладку готового кадра (synchronization2).
///
/// Порядок: запись в картинку закончена → картинка в `TRANSFER_SRC_OPTIMAL` → копия всей картинки в буфер →
/// картинка в раскладке готового кадра (для показа видимость даёт семафор «рендер готов», как у обычного перехода;
/// своя картинка читается дальше через свой барьер) → запись копии видна чтению хостом после fence сабмита.
pub(crate) fn record_image_to_host_copy(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    buffer: &HostBuffer,
    extent: vk::Extent2D,
    before: ImageBeforeCopy,
) {
    let range = vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1);
    let image_barrier = vk::ImageMemoryBarrier2::default()
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range);
    let (src_stage, src_access, old_layout) = match before {
        ImageBeforeCopy::ColorAttachment => (
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        ),
        // Кто писал картинку (вложение или compute), здесь неизвестно: ждём всё записанное раньше в этом буфере.
        ImageBeforeCopy::PresentReady => (
            vk::PipelineStageFlags2::ALL_COMMANDS,
            vk::AccessFlags2::MEMORY_WRITE,
            vk::ImageLayout::PRESENT_SRC_KHR,
        ),
        ImageBeforeCopy::ReadyForSampling => (
            vk::PipelineStageFlags2::ALL_COMMANDS,
            vk::AccessFlags2::MEMORY_WRITE,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        ),
    };
    let to_copy = [image_barrier
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
        .old_layout(old_layout)
        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)];
    // SAFETY: командный буфер в состоянии записи (контракт вызывающего), image — картинка swapchain этого кадра.
    unsafe {
        device.cmd_pipeline_barrier2(
            command_buffer,
            &vk::DependencyInfo::default().image_memory_barriers(&to_copy),
        )
    };

    let region = vk::BufferImageCopy::default()
        .buffer_offset(0)
        // Нули: строки в буфере плотно, без выравнивания (размер буфера посчитан так же).
        .buffer_row_length(0)
        .buffer_image_height(0)
        .image_subresource(
            vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1),
        )
        .image_extent(vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: 1,
        });
    // SAFETY: картинка в TRANSFER_SRC_OPTIMAL (барьер выше, usage TRANSFER_SRC проверяет владелец картинки), буфер с
    // TRANSFER_DST и размером под всю картинку (`receiving_buffer`), область — вся картинка.
    unsafe {
        device.cmd_copy_image_to_buffer(
            command_buffer,
            image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            buffer.buffer_handle(),
            &[region],
        );
    }

    // Стадия-получатель не пустая, чтобы за этим переходом мог встать следующий барьер (вторая копия той же картинки).
    let to_ready = [image_barrier
        .src_stage_mask(vk::PipelineStageFlags2::COPY)
        .src_access_mask(vk::AccessFlags2::NONE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_access_mask(vk::AccessFlags2::NONE)
        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        .new_layout(before.layout_after_copy())];
    let to_host = [vk::BufferMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::COPY)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::HOST)
        .dst_access_mask(vk::AccessFlags2::HOST_READ)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .buffer(buffer.buffer_handle())
        .offset(0)
        .size(vk::WHOLE_SIZE)];
    let dependency = vk::DependencyInfo::default()
        .image_memory_barriers(&to_ready)
        .buffer_memory_barriers(&to_host);
    // SAFETY: тот же командный буфер в состоянии записи; барьеры ссылаются на живые картинку и буфер.
    unsafe { device.cmd_pipeline_barrier2(command_buffer, &dependency) };
}
