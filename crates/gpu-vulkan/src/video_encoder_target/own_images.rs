//! Свои картинки цели кодера и буферы готовых кадров (только ПК, `sim-12`).
//!
//! За портом записи на ПК стоит обычный процесс, которому нужны байты YUV, а поверхности без экрана не предлагают
//! 10-битных форматов. Поэтому цель владеет картинками сама: в них пишет тот же код, что и в картинки swapchain
//! (компоновщики, карточка PiP, прямая запись ISP), а готовый кадр тем же сабмитом переводится в буфер
//! (`crate::yuv_convert`) и отдаётся приёмнику арендой.
//!
//! # Жизнь картинки и буфера
//! `свободна` → `acquire` занимает картинку и буфер → `record_ready_frame` пишет перевод → `deliver` (сабмит
//! завершён) отдаёт буфер арендой и освобождает картинку. Буфер свободен, когда приёмник уронил аренду.

use std::time::Duration;

use ash::vk;
use shell_contract::ready_frame::{ReadyFrameMemory, ReadyFrameRequest, WhenBuffersAreTaken};

use super::VideoEncoderError;
use super::buffer_pool::{BufferPool, Lease, Reservation};
use super::target::{AcquiredEncoderImage, EncoderImageSync, VideoEncoderAcquire};
use crate::context::{GpuContext, MemoryLocation};
use crate::error::{GpuError, run_step};
use crate::host_buffer::HostBuffer;
use crate::live_objects::{OwnedDeviceMemory, OwnedImage};
use crate::storage_image::SampledImageView;
use crate::yuv_convert::YuvConverter;

/// Раскладка, в которой своя картинка остаётся после записи кадра: её читает шейдер перевода.
pub(super) const OWN_READY_LAYOUT: vk::ImageLayout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;

/// Картинка с памятью GPU. Порядок полей = порядок уничтожения: картинка → память.
pub(super) struct OwnImage {
    image: OwnedImage,
    _memory: OwnedDeviceMemory,
}

impl OwnImage {
    pub(super) fn new(
        context: &GpuContext,
        extent: vk::Extent2D,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
    ) -> Result<Self, GpuError> {
        let device = context.device();
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: устройство валидно; info — живая локальная структура.
        let image = OwnedImage::from_raw(
            context,
            run_step(
                unsafe { device.create_image(&info, None) },
                "vkCreateImage(своя картинка кодера)",
            )?,
        );
        // SAFETY: картинка только что создана этим устройством.
        let requirements = unsafe { device.get_image_memory_requirements(image.handle()) };
        let memory = context.allocate_memory(requirements, MemoryLocation::DeviceLocal, "своя картинка кодера")?;
        // SAFETY: память подобрана по требованиям картинки и ещё не привязана; смещение 0.
        run_step(
            unsafe { device.bind_image_memory(image.handle(), memory.handle(), 0) },
            "vkBindImageMemory(своя картинка кодера)",
        )?;
        Ok(Self { image, _memory: memory })
    }

    pub(super) fn handle(&self) -> vk::Image {
        self.image.handle()
    }
}

/// Готовый кадр в памяти процессора, арендованный у цели: пока аренда жива, буфер не переписывается. Переживает
/// отсоединение цели (буфер держит устройство живым сам).
pub struct ReadyFrameLease {
    lease: Lease<HostBuffer>,
    frame_bytes: usize,
}

impl ReadyFrameMemory for ReadyFrameLease {
    fn bytes(&self) -> &[u8] {
        // Буфер всегда есть (номер проверен при выдаче аренды); пустой срез вместо паники, если это не так.
        let Some(buffer) = self.lease.buffer() else {
            return &[];
        };
        // SAFETY: аренда выдана только после завершения сабмита с переводом, и пока она жива, пул не отдаёт этот буфер
        // под новый кадр — в память никто не пишет, пока живёт срез (он не переживает `&self`).
        unsafe { buffer.mapped_bytes_until_reused(self.frame_bytes) }
    }
}

/// Что происходит со своей картинкой.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageState {
    Free,
    /// Получена под кадр, перевод ещё не записан.
    Acquired {
        buffer: usize,
    },
    /// Перевод записан: после завершения сабмита кадр можно отдавать.
    Converted {
        buffer: usize,
    },
}

/// Свои картинки, буферы и переводчик. Порядок полей = порядок уничтожения: переводчик и буферы → картинки.
pub(super) struct OwnImages {
    converter: YuvConverter,
    buffers: BufferPool<HostBuffer>,
    images: Vec<OwnImage>,
    states: Vec<ImageState>,
    frame_slots: usize,
    when_taken: WhenBuffersAreTaken,
    /// Приёмник однажды не вернул буфер в срок: цель сломана, повторно этот срок не ждётся.
    stalled: Option<Duration>,
}

impl OwnImages {
    pub(super) fn new(
        context: &GpuContext,
        converter: YuvConverter,
        images: Vec<OwnImage>,
        frame_slots: usize,
        request: ReadyFrameRequest,
    ) -> Result<Self, GpuError> {
        let buffers = (0..request.buffers.get())
            .map(|_| converter.create_buffer(context))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            converter,
            buffers: BufferPool::new(buffers),
            states: vec![ImageState::Free; images.len()],
            images,
            frame_slots,
            when_taken: request.when_taken,
            stalled: None,
        })
    }

    /// Картинка с номером `index` (для барьеров и представлений цели).
    pub(super) fn image_handles(&self) -> Vec<vk::Image> {
        self.images.iter().map(OwnImage::handle).collect()
    }

    /// Свободная картинка и свободный буфер под следующий кадр. Картинку освобождает только поток рендера (отдавая
    /// кадр), поэтому без свободной картинки ответ сразу «занято»; буфер приёмника ждётся по его просьбе.
    pub(super) fn acquire(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        if frame_slot >= self.frame_slots {
            return Err(VideoEncoderError::InvalidFrameSlot {
                slot: frame_slot,
                capacity: self.frame_slots,
            });
        }
        let stalled_error = |waited, buffers| VideoEncoderError::ReadyBuffersTimeout { waited, buffers };
        if let Some(waited) = self.stalled {
            return Err(stalled_error(waited, self.buffers.len()));
        }
        let Some(image) = self.states.iter().position(|state| *state == ImageState::Free) else {
            return Ok(VideoEncoderAcquire::Busy);
        };
        let buffer = match self.buffers.reserve(self.when_taken) {
            Reservation::Reserved(buffer) => buffer,
            Reservation::Busy => return Ok(VideoEncoderAcquire::Busy),
            Reservation::TimedOut(waited) => {
                self.stalled = Some(waited);
                return Err(stalled_error(waited, self.buffers.len()));
            }
        };
        // Картинка свободна, значит сабмит с прошлым переводом из неё завершён: набор дескрипторов можно переписывать.
        self.converter.release_set_after_fence(image)?;
        let image_index = u32::try_from(image).map_err(|_| GpuError::InvalidState {
            what: "номер своей картинки не помещается в u32".to_owned(),
        })?;
        if let Some(state) = self.states.get_mut(image) {
            *state = ImageState::Acquired { buffer };
        }
        Ok(VideoEncoderAcquire::Ready(AcquiredEncoderImage {
            image_index,
            frame_slot,
            sync: EncoderImageSync::NoSemaphores,
        }))
    }

    fn state_of(&mut self, acquired: AcquiredEncoderImage) -> Result<&mut ImageState, GpuError> {
        self.states
            .get_mut(acquired.image_index as usize)
            .ok_or_else(|| GpuError::InvalidState {
                what: format!("индекс своей картинки кодера {} вне границ", acquired.image_index),
            })
    }

    /// Дописывает перевод картинки `source` (она в [`OWN_READY_LAYOUT`], запись в неё завершена в этом же буфере
    /// команд) в буфер кадра.
    pub(super) fn record_conversion(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
    ) -> Result<(), GpuError> {
        let ImageState::Acquired { buffer } = *self.state_of(acquired)? else {
            return Err(GpuError::InvalidState {
                what: "перевод записывается один раз и только для полученной картинки".to_owned(),
            });
        };
        let index = acquired.image_index as usize;
        let destination = self.buffers.buffer(buffer).ok_or_else(|| GpuError::InvalidState {
            what: format!("буфер готового кадра {buffer} вне пула"),
        })?;
        self.converter.record(command_buffer, index, source, destination)?;
        *self.state_of(acquired)? = ImageState::Converted { buffer };
        Ok(())
    }

    /// Отдаёт переведённый кадр арендой и освобождает картинку. Звать после завершения сабмита с переводом.
    pub(super) fn deliver(&mut self, acquired: AcquiredEncoderImage) -> Result<ReadyFrameLease, GpuError> {
        let ImageState::Converted { buffer } = *self.state_of(acquired)? else {
            return Err(GpuError::InvalidState {
                what: "отдать можно только кадр с записанным переводом".to_owned(),
            });
        };
        let lease = self.buffers.lend(buffer).ok_or_else(|| GpuError::InvalidState {
            what: format!("буфер готового кадра {buffer} не занят рендером"),
        })?;
        *self.state_of(acquired)? = ImageState::Free;
        Ok(ReadyFrameLease {
            lease,
            frame_bytes: self.converter.frame_bytes(),
        })
    }
}
