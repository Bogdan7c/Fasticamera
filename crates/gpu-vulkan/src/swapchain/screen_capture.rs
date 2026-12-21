//! Снимок экрана (`sim-07`, E154): копия картинки swapchain в память процессора тем же сабмитом, что и кадр.
//!
//! Зачем. Агенту и тестам настольной сборки нужна ровно та картинка, что ушла в окно (или в «никуда» без
//! окна): весь экран приложения — видоискатель и интерфейс вместе. Отдельного рисования «для снимка» нет:
//! копируется сама картинка показа, поэтому снимок без окна и снимок окна совпадают по построению.
//!
//! Как. Цель показа по запросу ([`ScreenCapture::arm`]) в конце следующего кадра вместо обычного перехода
//! «рисование → показ» записывает три шага: картинка → `TRANSFER_SRC`, копия в буфер процессора, картинка →
//! `PRESENT_SRC`. Сабмит общий с кадром, ожидания на потоке рендера нет: готовность читается опросом fence
//! слота кадра на следующих кадрах ([`super::DisplayTarget::take_screen_capture`]).
//!
//! Где можно. Только у поверхностей ПК: их swapchain создаётся с `TRANSFER_SRC` (см.
//! [`super::SwapchainImageUse`]). На Android модуля нет: телефонный путь показа не меняется.
//!
//! Что не делаем. Цвет не пересчитывается: в снимке те же закодированные значения, что ушли на экран, и пометка
//! пространства ([`DisplayColorSpace`]). Поворот картинки не применяется: на ПК он всегда тождественный, а
//! иной поворот снимок называет ошибкой, а не переворачивает молча.

use ash::vk;

use super::config::DisplayColorSpace;
use super::policy::SwapchainPlan;
use crate::context::GpuContext;
use crate::error::GpuError;
use crate::frame_ring::SlotIndex;
use crate::host_buffer::{HostBuffer, HostBufferUsage};
use crate::test_pattern::SurfaceTransform;

/// Байт на пиксель у всех форматов, которые выбирает политика swapchain (8:8:8:8 и 10:10:10:2).
const BYTES_PER_PIXEL: u64 = 4;

/// Снимок экрана: картинка показанного кадра в RGBA8 (закодированные значения, как ушли на экран).
#[derive(Clone, PartialEq, Eq)]
pub struct ScreenImage {
    /// Ширина в пикселях картинки swapchain.
    pub width: u32,
    /// Высота в пикселях картинки swapchain.
    pub height: u32,
    /// Цветовое пространство, в котором закодированы значения.
    pub color_space: DisplayColorSpace,
    /// Пиксели RGBA8 построчно сверху вниз, без выравнивания строк: `width * height * 4` байт.
    pub rgba8: Vec<u8>,
}

impl std::fmt::Debug for ScreenImage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Пиксели в отладочный вывод не идут: это мегабайты.
        formatter
            .debug_struct("ScreenImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("color_space", &self.color_space)
            .field("bytes", &self.rgba8.len())
            .finish()
    }
}

/// Почему снимок не получен. Варианты не сливаются: «не умеет», «нельзя сейчас» и «сломалось» вызывающий
/// обрабатывает по-разному.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScreenCaptureError {
    /// Поверхность не дала `TRANSFER_SRC`: swapchain без права копии, снимка не будет никогда.
    #[error("снимок экрана не поддерживается: {reason}")]
    NotSupported {
        /// Что именно не позволяет.
        reason: String,
    },
    /// Формат картинки, который снимок не умеет перевести в RGBA8.
    #[error("снимок экрана: формат картинки {format:?} не поддержан")]
    UnsupportedFormat {
        /// Формат swapchain.
        format: vk::Format,
    },
    /// Поворот картинки не тождественный: снимок не переворачивает картинку молча.
    #[error("снимок экрана: поворот картинки {transform:?} не поддержан")]
    UnsupportedTransform {
        /// Поворот, который применил бы дисплей.
        transform: SurfaceTransform,
    },
    /// Цель отсоединена (окна нет): снимать нечего.
    #[error("снимок экрана: цель показа отсоединена")]
    Detached,
    /// Ошибка Vulkan при подготовке или чтении копии.
    #[error("снимок экрана: {0}")]
    Gpu(String),
}

impl From<GpuError> for ScreenCaptureError {
    fn from(error: GpuError) -> Self {
        Self::Gpu(error.to_string())
    }
}

/// Чем кончился запрос снимка у цели показа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureArm {
    /// Снимок взведён этим запросом: его даст ближайший показанный кадр, нарисованный ПОСЛЕ запроса.
    Armed,
    /// Снимок уже ждёт (взведён раньше или копия ещё читается): этот запрос его не меняет. Тому, кому нужен
    /// кадр строго после своего запроса, придётся запросить снова, когда текущий снимок выдан.
    AlreadyPending,
}

/// Копия, записанная в сабмит кадра и ещё не прочитанная.
struct RecordedCopy {
    /// Слот кольца, чей fence говорит, что копия готова.
    slot: SlotIndex,
    /// Размер скопированной картинки.
    extent: vk::Extent2D,
    /// Формат картинки (для перевода в RGBA8).
    format: vk::Format,
    /// Цветовое пространство показа.
    color_space: DisplayColorSpace,
}

/// Состояние снимка внутри цели показа: «взведён», «записан в кадр», буфер приёма.
#[derive(Default)]
pub(super) struct ScreenCapture {
    /// Запрос ждёт ближайшего показанного кадра.
    armed: bool,
    /// Копия записана в сабмит, ждёт fence слота.
    recorded: Option<RecordedCopy>,
    /// Буфер приёма в памяти процессора; живёт между снимками и растёт под размер картинки.
    buffer: Option<HostBuffer>,
    /// Взведённый снимок не удалось записать в кадр (буфер не создан): причина ждёт выдачи вместо снимка.
    failure: Option<ScreenCaptureError>,
}

impl ScreenCapture {
    /// Взводит снимок ближайшего показанного кадра. Уже взведён или ждёт чтения — ничего не меняет
    /// ([`CaptureArm::AlreadyPending`]): запросы сливаются в один снимок.
    pub(super) fn arm(&mut self, plan: &SwapchainPlan) -> Result<CaptureArm, ScreenCaptureError> {
        if !plan.usage.contains(vk::ImageUsageFlags::TRANSFER_SRC) {
            return Err(ScreenCaptureError::NotSupported {
                reason: "картинки swapchain созданы без TRANSFER_SRC (поверхность не позволяет копию)".to_owned(),
            });
        }
        if plan.transform != SurfaceTransform::Identity {
            return Err(ScreenCaptureError::UnsupportedTransform {
                transform: plan.transform,
            });
        }
        // Формат проверяем при взводе: иначе копия ушла бы в сабмит, а отказ выяснился бы только при чтении.
        rgba8_layout(plan.surface_format.format)?;
        if self.armed || self.recorded.is_some() || self.failure.is_some() {
            return Ok(CaptureArm::AlreadyPending);
        }
        self.armed = true;
        Ok(CaptureArm::Armed)
    }

    /// Взведён ли снимок (следующий кадр нужно завершить копией).
    pub(super) fn wants_copy(&self) -> bool {
        self.armed && self.recorded.is_none()
    }

    /// Завершает запись кадра: копия и переход в показ, если снимок взведён; иначе — обычный переход.
    /// Ошибка подготовки буфера не роняет кадр: кадр уходит без копии, снимок получит ошибку при чтении.
    pub(super) fn record_end_of_frame(
        &mut self,
        context: &GpuContext,
        command_buffer: vk::CommandBuffer,
        image: vk::Image,
        plan: &SwapchainPlan,
        slot: SlotIndex,
    ) -> Result<(), ScreenCaptureError> {
        let device = context.device();
        if !self.wants_copy() {
            super::frame::LayoutTransition::ColorAttachmentToPresent.record(device, command_buffer, image);
            return Ok(());
        }
        let needed = u64::from(plan.extent.width) * u64::from(plan.extent.height) * BYTES_PER_PIXEL;
        let buffer = match self.receiving_buffer(context, needed) {
            Ok(buffer) => buffer,
            Err(error) => {
                // Кадр важнее снимка: показываем как обычно, снимок снимаем с взвода, причину отдаём ждущим.
                super::frame::LayoutTransition::ColorAttachmentToPresent.record(device, command_buffer, image);
                self.armed = false;
                self.failure = Some(error.clone());
                return Err(error);
            }
        };
        record_copy_then_present(device, command_buffer, image, buffer.buffer_handle(), plan.extent);
        self.armed = false;
        self.recorded = Some(RecordedCopy {
            slot,
            extent: plan.extent,
            format: plan.surface_format.format,
            color_space: plan.display_color_space,
        });
        Ok(())
    }

    /// Сабмит кадра с копией не принят: копии не будет, снимок снова ждёт кадра.
    pub(super) fn submit_rejected(&mut self) {
        if self.recorded.take().is_some() {
            self.armed = true;
        }
    }

    /// Готовую копию — в снимок. `slot_finished` отвечает, закончил ли GPU сабмит слота. `None` — копии
    /// нет или GPU ещё работает.
    pub(super) fn take_finished(
        &mut self,
        slot_finished: impl FnOnce(SlotIndex) -> Result<bool, GpuError>,
    ) -> Option<Result<ScreenImage, ScreenCaptureError>> {
        if let Some(failure) = self.failure.take() {
            return Some(Err(failure));
        }
        let slot = self.recorded.as_ref()?.slot;
        match slot_finished(slot) {
            Ok(false) => None,
            Ok(true) => {
                let copy = self.recorded.take()?;
                Some(self.read_copy(&copy))
            }
            Err(error) => {
                // Опрос fence сломан: копию бросаем, ждущий узнает причину.
                self.recorded = None;
                Some(Err(error.into()))
            }
        }
    }

    /// Буфер приёма нужного размера: старый переиспользуется, меньший заменяется.
    fn receiving_buffer(&mut self, context: &GpuContext, needed: u64) -> Result<&HostBuffer, ScreenCaptureError> {
        let fits = self.buffer.as_ref().is_some_and(|buffer| buffer.size_bytes() >= needed);
        if !fits {
            // Прежний буфер свободен: копия в него прочитана (`recorded` пуст — иначе снимок не взводится).
            // `ReadWriteStorage` несёт `TRANSFER_DST` — приёмник копии; память кэшируемая: CPU читает мегабайты.
            self.buffer = Some(HostBuffer::new_for_cpu_reads(
                context,
                needed,
                HostBufferUsage::ReadWriteStorage,
            )?);
        }
        self.buffer
            .as_ref()
            .ok_or_else(|| ScreenCaptureError::Gpu("буфер снимка не создан".to_owned()))
    }

    fn read_copy(&self, copy: &RecordedCopy) -> Result<ScreenImage, ScreenCaptureError> {
        let buffer = self
            .buffer
            .as_ref()
            .ok_or_else(|| ScreenCaptureError::Gpu("буфер снимка пропал до чтения".to_owned()))?;
        let pixels = u64::from(copy.extent.width) * u64::from(copy.extent.height);
        let length = usize::try_from(pixels * BYTES_PER_PIXEL)
            .map_err(|_| ScreenCaptureError::Gpu("снимок не помещается в адресное пространство".to_owned()))?;
        // Fence слота сигнален, а барьер «копия → чтение хостом» записан в том же сабмите: байты дописаны.
        let raw = buffer.read_bytes(0, length)?;
        Ok(ScreenImage {
            width: copy.extent.width,
            height: copy.extent.height,
            color_space: copy.color_space,
            rgba8: to_rgba8(copy.format, &raw)?,
        })
    }
}

/// Как разложены каналы в 32-битном пикселе формата swapchain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PixelLayout {
    /// Байты R, G, B, A.
    Rgba8,
    /// Байты B, G, R, A.
    Bgra8,
    /// Слово little-endian: R в битах 0–9, G 10–19, B 20–29, A 30–31.
    A2B10G10R10,
    /// Слово little-endian: B в битах 0–9, G 10–19, R 20–29, A 30–31.
    A2R10G10B10,
}

/// Раскладка пикселя для форматов, которые выбирает политика swapchain; иное — честный отказ.
fn rgba8_layout(format: vk::Format) -> Result<PixelLayout, ScreenCaptureError> {
    match format {
        vk::Format::R8G8B8A8_UNORM => Ok(PixelLayout::Rgba8),
        vk::Format::B8G8R8A8_UNORM => Ok(PixelLayout::Bgra8),
        vk::Format::A2B10G10R10_UNORM_PACK32 => Ok(PixelLayout::A2B10G10R10),
        vk::Format::A2R10G10B10_UNORM_PACK32 => Ok(PixelLayout::A2R10G10B10),
        other => Err(ScreenCaptureError::UnsupportedFormat { format: other }),
    }
}

/// Переводит сырые пиксели картинки swapchain в RGBA8. 10-битные каналы округляются до 8 бит, 2-битная
/// альфа растягивается на 0–255. Значения не перекодируются: какое число ушло на экран, такое и в снимке.
pub(super) fn to_rgba8(format: vk::Format, raw: &[u8]) -> Result<Vec<u8>, ScreenCaptureError> {
    let layout = rgba8_layout(format)?;
    let mut rgba = Vec::with_capacity(raw.len());
    for pixel in raw.chunks_exact(4) {
        let bytes = [pixel[0], pixel[1], pixel[2], pixel[3]];
        rgba.extend_from_slice(&match layout {
            PixelLayout::Rgba8 => bytes,
            PixelLayout::Bgra8 => [bytes[2], bytes[1], bytes[0], bytes[3]],
            PixelLayout::A2B10G10R10 => {
                let word = u32::from_le_bytes(bytes);
                [
                    ten_to_eight(word),
                    ten_to_eight(word >> 10),
                    ten_to_eight(word >> 20),
                    two_to_eight(word >> 30),
                ]
            }
            PixelLayout::A2R10G10B10 => {
                let word = u32::from_le_bytes(bytes);
                [
                    ten_to_eight(word >> 20),
                    ten_to_eight(word >> 10),
                    ten_to_eight(word),
                    two_to_eight(word >> 30),
                ]
            }
        });
    }
    Ok(rgba)
}

/// 10-битный канал (младшие 10 бит `value`) → 8 бит с округлением к ближайшему: 1023 → 255, 0 → 0.
fn ten_to_eight(value: u32) -> u8 {
    let channel = value & 0x3FF;
    // (c·255 + 511) / 1023 — ближайшее целое к c·255/1023; результат ≤ 255 по построению.
    u8::try_from((channel * 255 + 511) / 1023).unwrap_or(u8::MAX)
}

/// 2-битная альфа (младшие 2 бита `value`) → 8 бит: 0, 85, 170, 255.
fn two_to_eight(value: u32) -> u8 {
    u8::try_from((value & 0x3) * 85).unwrap_or(u8::MAX)
}

/// Записывает копию картинки в буфер и переход в показ (synchronization2).
///
/// Порядок: рисование закончило писать → картинка в `TRANSFER_SRC_OPTIMAL` → копия всей картинки в буфер →
/// картинка в `PRESENT_SRC_KHR` (видимость для показа даёт семафор «рендер готов», как у обычного перехода) →
/// запись копии видна чтению хостом после fence слота.
fn record_copy_then_present(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    buffer: vk::Buffer,
    extent: vk::Extent2D,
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
    let to_copy = [image_barrier
        .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
        .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
        .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)];
    // SAFETY: командный буфер в состоянии записи (контракт цели показа), image — картинка swapchain этого кадра.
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
    // SAFETY: картинка в TRANSFER_SRC_OPTIMAL (барьер выше), буфер с TRANSFER_DST и размером под всю картинку
    // (`receiving_buffer`), область — вся картинка.
    unsafe {
        device.cmd_copy_image_to_buffer(
            command_buffer,
            image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            buffer,
            &[region],
        );
    }

    let to_present = [image_barrier
        .src_stage_mask(vk::PipelineStageFlags2::COPY)
        .src_access_mask(vk::AccessFlags2::NONE)
        .dst_stage_mask(vk::PipelineStageFlags2::NONE)
        .dst_access_mask(vk::AccessFlags2::NONE)
        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)];
    let to_host = [vk::BufferMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::COPY)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::HOST)
        .dst_access_mask(vk::AccessFlags2::HOST_READ)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .buffer(buffer)
        .offset(0)
        .size(vk::WHOLE_SIZE)];
    let dependency = vk::DependencyInfo::default()
        .image_memory_barriers(&to_present)
        .buffer_memory_barriers(&to_host);
    // SAFETY: тот же командный буфер в состоянии записи; барьеры ссылаются на живые картинку и буфер.
    unsafe { device.cmd_pipeline_barrier2(command_buffer, &dependency) };
}

#[cfg(test)]
#[path = "screen_capture_tests.rs"]
mod tests;
