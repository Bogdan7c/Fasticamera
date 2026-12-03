//! [`ByteStorageImage`] — однобайтовая целочисленная storage-картинка (`VK_FORMAT_R8_UINT`,
//! квалификатор GLSL `r8ui`): compute-шейдер пишет её через `imageStore` (раскладка `GENERAL`),
//! а следующий compute-проход читает `texelFetch` через `utexture2D` (раскладка
//! `SHADER_READ_ONLY_OPTIMAL`).
//!
//! Нужна компактным поклеточным картам (карта накопления и флаги насыщения временного слоя
//! шумодава: 1 байт на ячейку 2×2 вместо 8 байт `4 × f16`, бэклог 22 плана `denoise`).
//! Линейная фильтрация для целочисленного формата в Vulkan не определена и не запрашивается.
//!
//! Требует `shaderStorageImageExtendedFormats` и поддержки `STORAGE_IMAGE | SAMPLED_IMAGE |
//! TRANSFER_SRC` у `VK_FORMAT_R8_UINT` (включено и на RADV, и на Adreno 740). При отсутствии
//! возвращает [`GpuError::Unsupported`] без выделения объектов Vulkan.

use ash::vk;

use crate::compute::DescriptorResource;
use crate::context::{GpuContext, MemoryLocation};
use crate::error::{GpuError, run_step};
use crate::hardware_buffer_cache::queue_handoff::ConsumerStage;
use crate::host_buffer::{HostBuffer, HostBufferUsage};
use crate::live_objects::{OwnedDeviceMemory, OwnedImage, OwnedImageView};
use crate::storage_image::StorageImagePreviousUse;
use crate::storage_image::transitions::{
    COMPUTE_WRITE, DestinationScope, SourceScope, record_image_barrier, sampled_read,
};

/// Возможности `VK_FORMAT_R8_UINT`, без которых однобайтовая storage-картинка не годится.
const REQUIRED_FEATURES: vk::FormatFeatureFlags = vk::FormatFeatureFlags::from_raw(
    vk::FormatFeatureFlags::STORAGE_IMAGE.as_raw()
        | vk::FormatFeatureFlags::SAMPLED_IMAGE.as_raw()
        | vk::FormatFeatureFlags::TRANSFER_SRC.as_raw(),
);

/// Однобайтовая storage-картинка `VK_FORMAT_R8_UINT`. Порядок полей = порядок уничтожения:
/// представление → картинка → память.
pub struct ByteStorageImage {
    view: OwnedImageView,
    image: OwnedImage,
    _memory: OwnedDeviceMemory,
    extent: vk::Extent2D,
    context: GpuContext,
}

impl std::fmt::Debug for ByteStorageImage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "ByteStorageImage({}x{}, R8_UINT)",
            self.extent.width, self.extent.height
        )
    }
}

impl ByteStorageImage {
    /// Создаёт картинку `R8_UINT` размера `extent`. Нулевой размер и размер сверх лимита —
    /// `InvalidArgument`; нет поддержки формата или расширенных форматов storage-картинок —
    /// `Unsupported`. Содержимое не определено (первый переход — из
    /// [`StorageImagePreviousUse::NotUsedYet`]).
    pub fn new(context: &GpuContext, extent: vk::Extent2D) -> Result<Self, GpuError> {
        let limit = context.max_image_dimension_2d();
        let vk::Extent2D { width, height } = extent;
        if width == 0 || height == 0 || width > limit || height > limit {
            return Err(GpuError::InvalidArgument {
                what: format!("размер R8_UINT storage-картинки {width}x{height} вне 1..={limit}"),
            });
        }
        let extended = context.capabilities().storage_image_extended_formats;
        let features = context.optimal_tiling_features(vk::Format::R8_UINT);
        check_r8_uint_support(extended, features)?;

        let device = context.device();
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8_UINT)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: устройство валидно; image_info — живая локальная структура.
        let image = OwnedImage::from_raw(
            context,
            run_step(
                unsafe { device.create_image(&image_info, None) },
                "vkCreateImage(r8_uint)",
            )?,
        );
        // SAFETY: картинка только что создана этим устройством.
        let requirements = unsafe { device.get_image_memory_requirements(image.handle()) };
        let memory = context.allocate_memory(requirements, MemoryLocation::DeviceLocal, "r8_uint-картинка")?;
        // SAFETY: память подобрана по требованиям картинки и ещё не привязана; смещение 0.
        run_step(
            unsafe { device.bind_image_memory(image.handle(), memory.handle(), 0) },
            "vkBindImageMemory(r8_uint)",
        )?;
        let view_info = vk::ImageViewCreateInfo::default()
            .image(image.handle())
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(vk::Format::R8_UINT)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: картинка с привязанной памятью; формат совпадает.
        let view = OwnedImageView::from_raw(
            context,
            run_step(
                unsafe { device.create_image_view(&view_info, None) },
                "vkCreateImageView(r8_uint)",
            )?,
        );
        Ok(Self {
            view,
            image,
            _memory: memory,
            extent,
            context: context.clone(),
        })
    }

    /// Размер, тексели.
    pub fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    /// Логический размер данных в байтах (`width × height`).
    pub fn size_bytes(&self) -> u64 {
        u64::from(self.extent.width) * u64::from(self.extent.height)
    }

    /// Ресурс для привязки [`crate::compute::BindingKind::StorageImageWrite`] (`uimage2D`, `GENERAL`).
    pub fn storage_binding(&self) -> DescriptorResource {
        DescriptorResource::StorageImage {
            view: self.view.handle(),
        }
    }

    /// Ресурс для чтения в compute через [`crate::compute::BindingKind::SampledImage`] (`utexture2D`,
    /// `SHADER_READ_ONLY_OPTIMAL`, `texelFetch`).
    pub fn sampled_binding(&self) -> DescriptorResource {
        DescriptorResource::ReadOnlyImage {
            view: self.view.handle(),
        }
    }

    /// Ресурс для чтения в compute через [`crate::compute::BindingKind::CombinedNearestSampler`]
    /// (`usampler2D`, `SHADER_READ_ONLY_OPTIMAL`, `textureGather`). Сэмплер ближайшего текселя
    /// с зажимом краёв задаётся неизменяемо на уровне раскладки пайплайна.
    pub fn nearest_sampler_binding(&self) -> DescriptorResource {
        self.sampled_binding()
    }

    /// Готовит картинку к записи в compute после `previous` (раскладка `GENERAL`).
    pub fn record_prepare_for_compute_write(
        &self,
        command_buffer: vk::CommandBuffer,
        previous: StorageImagePreviousUse,
    ) {
        record_image_barrier(
            self.context.device(),
            command_buffer,
            self.image.handle(),
            previous.source_scope(),
            COMPUTE_WRITE,
        );
    }

    /// Отдаёт записанное compute-шейдером на чтение стадии `reader` (`SHADER_READ_ONLY_OPTIMAL`).
    pub fn record_compute_write_to_sampled_read(&self, command_buffer: vk::CommandBuffer, reader: ConsumerStage) {
        record_image_barrier(
            self.context.device(),
            command_buffer,
            self.image.handle(),
            StorageImagePreviousUse::ComputeWrite.source_scope(),
            sampled_read(reader),
        );
    }

    /// Блокирующее чтение всех байтов картинки построчно сверху вниз (тесты паритета и стенд).
    /// Раскладка после чтения возвращается к `current_use`; `NotUsedYet` — `InvalidState`.
    pub fn read_bytes_blocking(&self, current_use: StorageImagePreviousUse) -> Result<Vec<u8>, GpuError> {
        let restore = restore_scope(current_use)?;
        let byte_count = self.size_bytes();
        let staging = HostBuffer::new(&self.context, byte_count, HostBufferUsage::ReadWriteStorage)?;
        let device = self.context.device();
        let to_transfer = DestinationScope {
            layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            stage: vk::PipelineStageFlags2::COPY,
            access: vk::AccessFlags2::TRANSFER_READ,
        };
        let image = self.image.handle();
        let extent = self.extent;
        self.context.run_one_shot(|command_buffer| {
            record_image_barrier(device, command_buffer, image, current_use.source_scope(), to_transfer);
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: extent.width,
                    height: extent.height,
                    depth: 1,
                });
            // SAFETY: командный буфер в записи; картинка в TRANSFER_SRC_OPTIMAL; буфер вмещает w*h байт.
            unsafe {
                device.cmd_copy_image_to_buffer(
                    command_buffer,
                    image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    staging.buffer_handle(),
                    &[region],
                );
            }
            let copy_done = SourceScope {
                layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                stage: vk::PipelineStageFlags2::COPY,
                access: vk::AccessFlags2::NONE,
            };
            if let Some(restore) = restore {
                record_image_barrier(device, command_buffer, image, copy_done, restore);
            }
            let host_barrier = [vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(staging.buffer_handle())
                .offset(0)
                .size(vk::WHOLE_SIZE)];
            // SAFETY: командный буфер в записи; буфер принадлежит устройству.
            unsafe {
                device.cmd_pipeline_barrier2(
                    command_buffer,
                    &vk::DependencyInfo::default().buffer_memory_barriers(&host_barrier),
                );
            }
            Ok(())
        })?;
        let length = usize::try_from(byte_count).map_err(|_| GpuError::InvalidArgument {
            what: "размер readback R8_UINT не помещается в usize".to_owned(),
        })?;
        staging.read_bytes(0, length)
    }
}

/// Проверяет поддержку `VK_FORMAT_R8_UINT` как storage + sampled + transfer_src.
fn check_r8_uint_support(extended_formats_enabled: bool, features: vk::FormatFeatureFlags) -> Result<(), GpuError> {
    if extended_formats_enabled && features.contains(REQUIRED_FEATURES) {
        return Ok(());
    }
    Err(GpuError::Unsupported {
        what: format!(
            "R8_UINT storage-картинка не поддерживается: extended_formats={extended_formats_enabled}, \
             features={features:?}, нужны {REQUIRED_FEATURES:?}"
        ),
    })
}

fn restore_scope(current_use: StorageImagePreviousUse) -> Result<Option<DestinationScope>, GpuError> {
    match current_use {
        StorageImagePreviousUse::NotUsedYet => Err(GpuError::InvalidState {
            what: "readback R8_UINT storage-картинки до первой записи: содержимое не определено".to_owned(),
        }),
        StorageImagePreviousUse::ComputeWrite => Ok(Some(COMPUTE_WRITE)),
        StorageImagePreviousUse::SampledRead(reader) => Ok(Some(sampled_read(reader))),
        StorageImagePreviousUse::TransferRead => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_check_requires_extended_formats_and_all_flags() {
        assert_eq!(check_r8_uint_support(true, REQUIRED_FEATURES), Ok(()));
        assert!(matches!(
            check_r8_uint_support(false, REQUIRED_FEATURES),
            Err(GpuError::Unsupported { .. })
        ));
        let without_storage = REQUIRED_FEATURES & !vk::FormatFeatureFlags::STORAGE_IMAGE;
        assert!(matches!(
            check_r8_uint_support(true, without_storage),
            Err(GpuError::Unsupported { .. })
        ));
    }

    #[test]
    fn restore_scope_rejects_unused_image() {
        assert!(matches!(
            restore_scope(StorageImagePreviousUse::NotUsedYet),
            Err(GpuError::InvalidState { .. })
        ));
        assert_eq!(restore_scope(StorageImagePreviousUse::TransferRead), Ok(None));
        assert!(restore_scope(StorageImagePreviousUse::ComputeWrite).is_ok());
    }
}
