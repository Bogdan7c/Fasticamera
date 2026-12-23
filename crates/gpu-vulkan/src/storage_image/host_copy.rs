//! Копия storage-картинки в буфер, читаемый CPU, посреди чужого командного буфера (кадры-эталоны сцены, FR124).
//!
//! В отличие от [`super::readback`] (блокирующее чтение для тестов и диагностики) здесь только запись команд: копия
//! идёт тем же сабмитом, что и проход, написавший картинку, а читает её владелец после fence этого сабмита.

use ash::vk;

use super::StorageImage;
use super::transitions::{DestinationScope, SourceScope, record_image_barrier, sampled_read};
use crate::error::GpuError;
use crate::hardware_buffer_cache::queue_handoff::ConsumerStage;
use crate::host_buffer::{HostBuffer, HostBufferUsage};

impl StorageImage {
    /// Записывает копию всей картинки в `destination`, строки подряд без выравнивания
    /// (`size_bytes()` байт с начала буфера).
    ///
    /// Картинка должна быть отдана на чтение стадии `reader` (раскладка `SHADER_READ_ONLY_OPTIMAL`) и возвращается
    /// в то же состояние: постороннее копирование не меняет того, что владелец знает о прошлом использовании.
    /// Буфер меньше картинки или не приёмник копирования — `InvalidArgument`, команд тогда не пишется.
    pub fn record_copy_to_host_buffer(
        &self,
        command_buffer: vk::CommandBuffer,
        reader: ConsumerStage,
        destination: &HostBuffer,
    ) -> Result<(), GpuError> {
        if destination.usage() != HostBufferUsage::ReadWriteStorage || destination.size_bytes() < self.size_bytes() {
            return Err(GpuError::InvalidArgument {
                what: format!(
                    "копия картинки {:?} ({} байт) не помещается в {destination:?}",
                    self.extent,
                    self.size_bytes()
                ),
            });
        }
        let device = self.context().device();
        // Чтение → чтение, но раскладка меняется: цепочка зависимостей идёт через стадию читателя, в которую
        // предыдущий барьер уже сделал запись доступной.
        record_image_barrier(
            device,
            command_buffer,
            self.image_handle(),
            SourceScope {
                layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                stage: reader.pipeline_stage(),
                access: vk::AccessFlags2::NONE,
            },
            DestinationScope {
                layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                stage: vk::PipelineStageFlags2::COPY,
                access: vk::AccessFlags2::TRANSFER_READ,
            },
        );
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D {
                width: self.extent.width,
                height: self.extent.height,
                depth: 1,
            });
        // SAFETY: картинка только что переведена в TRANSFER_SRC_OPTIMAL и несёт usage TRANSFER_SRC (все
        // `StorageImageUsage`); буфер приёмник копии и не меньше картинки (проверено выше); оба с этого устройства.
        unsafe {
            device.cmd_copy_image_to_buffer(
                command_buffer,
                self.image_handle(),
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                destination.buffer_handle(),
                std::slice::from_ref(&region),
            );
        }
        // Обратно в ту раскладку и на ту стадию, что были: владелец картинки про копию не знает.
        record_image_barrier(
            device,
            command_buffer,
            self.image_handle(),
            SourceScope {
                layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                stage: vk::PipelineStageFlags2::COPY,
                access: vk::AccessFlags2::NONE,
            },
            sampled_read(reader),
        );
        // Запись копии видна чтению хостом после fence сабмита.
        let host_read = [vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(destination.buffer_handle())
            .size(vk::WHOLE_SIZE)];
        let dependency = vk::DependencyInfo::default().buffer_memory_barriers(&host_read);
        // SAFETY: командный буфер в состоянии записи вне рендеринга (контракт вызывающего); буфер жив.
        unsafe { device.cmd_pipeline_barrier2(command_buffer, &dependency) };
        Ok(())
    }
}
