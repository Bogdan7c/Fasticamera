//! [`Lut3dImage`] — трёхмерная текстура `VK_FORMAT_R16G16B16A16_SFLOAT` (`image3D` / `sampler3D`)
//! для аппаратной трилинейной интерполяции 3D-LUT через TMU.
//!
//! Запекается compute-шейдером через `imageStore` в раскладке `GENERAL`, затем переводится
//! барьером в `SHADER_READ_ONLY_OPTIMAL` для чтения через `BindingKind::CombinedImageSampler`
//! (линейный сэмплер с `CLAMP_TO_EDGE` принадлежит набору дескрипторов пайплайна).

use ash::vk;

use crate::compute::DescriptorResource;
use crate::context::{GpuContext, MemoryLocation};
use crate::error::{GpuError, run_step};
use crate::hardware_buffer_cache::queue_handoff::ConsumerStage;
use crate::live_objects::{OwnedDeviceMemory, OwnedImage, OwnedImageView};
use crate::storage_image::StorageImagePreviousUse;
use crate::storage_image::transitions::{COMPUTE_WRITE, record_image_barrier, sampled_read};

/// Минимальный и максимальный допустимый размер решётки 3D-LUT по каждой оси.
pub const MIN_LUT3D_SIZE: u32 = 2;
pub const MAX_LUT3D_SIZE: u32 = 65;

/// Возможности `VK_FORMAT_R16G16B16A16_SFLOAT` для запекания в compute и трилинейной выборки TMU.
const REQUIRED_FEATURES: vk::FormatFeatureFlags = vk::FormatFeatureFlags::from_raw(
    vk::FormatFeatureFlags::STORAGE_IMAGE.as_raw()
        | vk::FormatFeatureFlags::SAMPLED_IMAGE.as_raw()
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR.as_raw(),
);

/// Трёхмерная LUT-текстура `N×N×N` в `RGBA16F`. Порядок полей = порядок уничтожения:
/// представление → картинка → память.
pub struct Lut3dImage {
    view: OwnedImageView,
    image: OwnedImage,
    _memory: OwnedDeviceMemory,
    grid_size: u32,
    context: GpuContext,
}

impl std::fmt::Debug for Lut3dImage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Lut3dImage({}³ RGBA16F)", self.grid_size)
    }
}

impl Lut3dImage {
    /// Создаёт 3D-текстуру `grid_size³` (`2..=65`). Неверный размер — `InvalidArgument`;
    /// отсутствие поддержки формата — `Unsupported`. Содержимое не определено (первый переход —
    /// из [`StorageImagePreviousUse::NotUsedYet`]).
    pub fn new(context: &GpuContext, grid_size: u32) -> Result<Self, GpuError> {
        check_grid_size(grid_size)?;
        let features = context.optimal_tiling_features(vk::Format::R16G16B16A16_SFLOAT);
        check_rgba16f_3d_support(features)?;

        let device = context.device();
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_3D)
            .format(vk::Format::R16G16B16A16_SFLOAT)
            .extent(vk::Extent3D {
                width: grid_size,
                height: grid_size,
                depth: grid_size,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: устройство валидно; image_info — живая локальная структура.
        let image = OwnedImage::from_raw(
            context,
            run_step(
                unsafe { device.create_image(&image_info, None) },
                "vkCreateImage(lut3d)",
            )?,
        );
        // SAFETY: картинка только что создана этим устройством.
        let requirements = unsafe { device.get_image_memory_requirements(image.handle()) };
        let memory = context.allocate_memory(requirements, MemoryLocation::DeviceLocal, "3D-LUT текстура")?;
        // SAFETY: память подобрана по требованиям картинки и ещё не привязана; смещение 0.
        run_step(
            unsafe { device.bind_image_memory(image.handle(), memory.handle(), 0) },
            "vkBindImageMemory(lut3d)",
        )?;
        let view_info = vk::ImageViewCreateInfo::default()
            .image(image.handle())
            .view_type(vk::ImageViewType::TYPE_3D)
            .format(vk::Format::R16G16B16A16_SFLOAT)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: картинка с привязанной памятью; тип 3D и формат совпадают.
        let view = OwnedImageView::from_raw(
            context,
            run_step(
                unsafe { device.create_image_view(&view_info, None) },
                "vkCreateImageView(lut3d)",
            )?,
        );
        Ok(Self {
            view,
            image,
            _memory: memory,
            grid_size,
            context: context.clone(),
        })
    }

    /// Число узлов по каждой оси (`N`).
    pub fn grid_size(&self) -> u32 {
        self.grid_size
    }

    /// Логический размер данных текстуры (`N³ × 8` байт для `RGBA16F`).
    pub fn size_bytes(&self) -> u64 {
        u64::from(self.grid_size).pow(3) * 8
    }

    /// Ресурс для записи в compute (`BindingKind::StorageImageWrite`, `image3D` `rgba16f`, `GENERAL`).
    pub fn storage_binding(&self) -> DescriptorResource {
        DescriptorResource::StorageImage {
            view: self.view.handle(),
        }
    }

    /// Ресурс для трилинейного чтения TMU (`BindingKind::CombinedImageSampler`, `sampler3D`,
    /// `SHADER_READ_ONLY_OPTIMAL`).
    pub fn sampled_binding(&self) -> DescriptorResource {
        DescriptorResource::ReadOnlyImage {
            view: self.view.handle(),
        }
    }

    /// Готовит 3D-текстуру к записи/перепеканию в compute после `previous` (раскладка `GENERAL`).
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

    /// Переводит запечённую в compute 3D-текстуру в `SHADER_READ_ONLY_OPTIMAL` для чтения сэмплером.
    pub fn record_compute_write_to_sampled_read(&self, command_buffer: vk::CommandBuffer, reader: ConsumerStage) {
        record_image_barrier(
            self.context.device(),
            command_buffer,
            self.image.handle(),
            StorageImagePreviousUse::ComputeWrite.source_scope(),
            sampled_read(reader),
        );
    }
}

fn check_grid_size(grid_size: u32) -> Result<(), GpuError> {
    if (MIN_LUT3D_SIZE..=MAX_LUT3D_SIZE).contains(&grid_size) {
        return Ok(());
    }
    Err(GpuError::InvalidArgument {
        what: format!("размер 3D-LUT {grid_size}³ вне допустимого {MIN_LUT3D_SIZE}..={MAX_LUT3D_SIZE}"),
    })
}

fn check_rgba16f_3d_support(features: vk::FormatFeatureFlags) -> Result<(), GpuError> {
    if features.contains(REQUIRED_FEATURES) {
        return Ok(());
    }
    Err(GpuError::Unsupported {
        what: format!("RGBA16F 3D-LUT не поддерживается: features={features:?}, нужны {REQUIRED_FEATURES:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_size_rejects_out_of_range_values() {
        for bad in [0_u32, 1, 66, 128] {
            assert!(
                matches!(check_grid_size(bad), Err(GpuError::InvalidArgument { .. })),
                "size={bad}"
            );
        }
        for ok in [2_u32, 17, 33, 65] {
            assert_eq!(check_grid_size(ok), Ok(()), "size={ok}");
        }
    }

    #[test]
    fn support_check_requires_linear_sampled_and_storage() {
        assert_eq!(check_rgba16f_3d_support(REQUIRED_FEATURES), Ok(()));
        let without_linear = REQUIRED_FEATURES & !vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
        assert!(matches!(
            check_rgba16f_3d_support(without_linear),
            Err(GpuError::Unsupported { .. })
        ));
    }
}
