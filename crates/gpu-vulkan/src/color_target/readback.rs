//! Чтение цветовой цели на CPU: в `[f32; 4]` (тесты) или «сырыми» байтами (дайджест стенда насыщения).
//!
//! Блокирующая разовая отправка. Раскладка цели после чтения возвращается к той, что была
//! (`current_use`): readback не меняет состояние, которым владеет вызывающий.

use ash::vk;

use super::{
    ColorTarget, ColorTargetFormat, ColorTargetPreviousUse, ImageScope, record_image_barrier, transfer_read_scope,
};
use crate::error::GpuError;
use crate::host_buffer::{HostBuffer, HostBufferUsage};
use crate::host_readback::HostReadbackBuffer;
use crate::rgba8_image::Rgba8StorageImage;
use crate::storage_image::StorageImageFormat;
use crate::storage_image::readback::decode_texels;

/// Читает все пиксели цели построчно сверху вниз. `current_use` — как цель использовали последним.
/// `NotUsedYet` — `InvalidState`: читать нечего.
pub(crate) fn read_color_target_rgba(
    target: &ColorTarget,
    current_use: ColorTargetPreviousUse,
) -> Result<Vec<[f32; 4]>, GpuError> {
    let bytes = read_color_target_bytes(target, current_use)?;
    Ok(decode_color_texels(target.target_format(), &bytes))
}

/// Читает «сырые» байты цели: плотные строки `extent.width × extent.height` текселей формата цели (без
/// раскодирования в `f32`). Контракт — как у [`read_color_target_rgba`].
pub(crate) fn read_color_target_bytes(
    target: &ColorTarget,
    current_use: ColorTargetPreviousUse,
) -> Result<Vec<u8>, GpuError> {
    let restore = current_use.restore_scope_after_copy()?;
    let context = target.context();
    let extent = target.extent();
    let byte_count =
        u64::from(extent.width) * u64::from(extent.height) * u64::from(target.target_format().bytes_per_texel());
    let staging = HostBuffer::new(context, byte_count, HostBufferUsage::ReadWriteStorage)?;
    let device = context.device();
    context.run_one_shot(|command_buffer| {
        record_image_barrier(
            device,
            command_buffer,
            target.image_handle(),
            current_use.source_scope(),
            transfer_read_scope(),
        );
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
        // SAFETY: командный буфер в состоянии записи; цель в TRANSFER_SRC_OPTIMAL (барьер выше); буфер
        // вмещает w*h*texel байт плотными строками.
        unsafe {
            device.cmd_copy_image_to_buffer(
                command_buffer,
                target.image_handle(),
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                staging.buffer_handle(),
                &[region],
            );
        }
        if let Some(restore) = restore {
            let copy_done = ImageScope {
                access: vk::AccessFlags2::NONE,
                ..transfer_read_scope()
            };
            record_image_barrier(device, command_buffer, target.image_handle(), copy_done, restore);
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
        // SAFETY: командный буфер в состоянии записи; буфер принадлежит устройству.
        unsafe {
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().buffer_memory_barriers(&host_barrier),
            );
        }
        Ok(())
    })?;
    let length = usize::try_from(byte_count).map_err(|_| GpuError::InvalidArgument {
        what: "размер readback не помещается в usize".to_owned(),
    })?;
    staging.read_bytes(0, length)
}

/// Записывает в командный буфер копирование содержимого цели в [`HostReadbackBuffer`] (без ожидания GPU).
///
/// После завершения работы [`ColorTarget`] остаётся в `TRANSFER_SRC_OPTIMAL` (как при `TransferRead`), а
/// буфер переводится барьером в видимость хоста (`record_transfer_write_to_host_read`).
pub(crate) fn record_copy_to_host_readback(
    target: &ColorTarget,
    command_buffer: vk::CommandBuffer,
    current_use: ColorTargetPreviousUse,
    destination: &HostReadbackBuffer,
) -> Result<(), GpuError> {
    if current_use == ColorTargetPreviousUse::NotUsedYet {
        return Err(GpuError::InvalidState {
            what: "копирование ColorTarget в HostReadbackBuffer до первой записи".to_owned(),
        });
    }
    let extent = target.extent();
    let expected_bytes =
        u64::from(extent.width) * u64::from(extent.height) * u64::from(target.target_format().bytes_per_texel());
    if destination.size_bytes() != expected_bytes {
        return Err(GpuError::InvalidArgument {
            what: format!(
                "размер HostReadbackBuffer {} байт не совпадает с ожидаемым {} ({}x{})",
                destination.size_bytes(),
                expected_bytes,
                extent.width,
                extent.height
            ),
        });
    }
    let device = target.context().device();
    record_image_barrier(
        device,
        command_buffer,
        target.image_handle(),
        current_use.source_scope(),
        transfer_read_scope(),
    );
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
    // SAFETY: командный буфер в состоянии записи вне render pass; цель в TRANSFER_SRC_OPTIMAL, буфер
    // вмещает ровно expected_bytes и создан с TRANSFER_DST.
    unsafe {
        device.cmd_copy_image_to_buffer(
            command_buffer,
            target.image_handle(),
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            destination.buffer_handle(),
            &[region],
        );
    }
    destination.record_transfer_write_to_host_read(command_buffer);
    Ok(())
}

/// Записывает в командный буфер копирование цели `Rgba8Unorm` в [`Rgba8StorageImage`] (без ожидания GPU).
///
/// После копирования приёмник переводится в [`Rgba8StorageImage::TRANSFER_SOURCE_LAYOUT`] (`ALL_TRANSFER /
/// TRANSFER_READ`), готовый к показу через `EncoderInputTarget::present_once`.
pub(crate) fn record_copy_to_rgba8_storage(
    target: &ColorTarget,
    command_buffer: vk::CommandBuffer,
    current_use: ColorTargetPreviousUse,
    destination: &Rgba8StorageImage,
) -> Result<(), GpuError> {
    if current_use == ColorTargetPreviousUse::NotUsedYet {
        return Err(GpuError::InvalidState {
            what: "копирование ColorTarget в Rgba8StorageImage до первой записи".to_owned(),
        });
    }
    if target.target_format() != ColorTargetFormat::Rgba8Unorm {
        return Err(GpuError::InvalidArgument {
            what: format!(
                "ожидался формат ColorTargetFormat::Rgba8Unorm, получено {:?}",
                target.target_format()
            ),
        });
    }
    if target.extent() != destination.extent() {
        return Err(GpuError::InvalidArgument {
            what: format!(
                "размеры ColorTarget {}x{} и Rgba8StorageImage {}x{} не совпадают",
                target.extent().width,
                target.extent().height,
                destination.extent().width,
                destination.extent().height
            ),
        });
    }
    let device = target.context().device();
    record_image_barrier(
        device,
        command_buffer,
        target.image_handle(),
        current_use.source_scope(),
        transfer_read_scope(),
    );
    let dst_write_scope = ImageScope {
        layout: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        stage: vk::PipelineStageFlags2::COPY,
        access: vk::AccessFlags2::TRANSFER_WRITE,
    };
    record_image_barrier(
        device,
        command_buffer,
        destination.handle(),
        ImageScope {
            layout: vk::ImageLayout::UNDEFINED,
            stage: vk::PipelineStageFlags2::ALL_TRANSFER,
            access: vk::AccessFlags2::NONE,
        },
        dst_write_scope,
    );
    let extent = target.extent();
    let subresource = vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    let region = vk::ImageCopy::default()
        .src_subresource(subresource)
        .dst_subresource(subresource)
        .extent(vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: 1,
        });
    // SAFETY: командный буфер в состоянии записи вне render pass; источник R8G8B8A8_UNORM в
    // TRANSFER_SRC_OPTIMAL, приёмник R8G8B8A8_UNORM в TRANSFER_DST_OPTIMAL одинакового размера.
    unsafe {
        device.cmd_copy_image(
            command_buffer,
            target.image_handle(),
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            destination.handle(),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[region],
        );
    }
    record_image_barrier(
        device,
        command_buffer,
        destination.handle(),
        dst_write_scope,
        ImageScope {
            layout: Rgba8StorageImage::TRANSFER_SOURCE_LAYOUT,
            stage: vk::PipelineStageFlags2::ALL_TRANSFER,
            access: vk::AccessFlags2::TRANSFER_READ,
        },
    );
    Ok(())
}

/// Раскодирует плотные тексели формата цели в `[r, g, b, a]`.
fn decode_color_texels(format: ColorTargetFormat, bytes: &[u8]) -> Vec<[f32; 4]> {
    match format {
        ColorTargetFormat::Rgba8Unorm => bytes
            .chunks_exact(4)
            .map(|chunk| {
                let unorm = |index: usize| f32::from(chunk[index]) / 255.0;
                [unorm(0), unorm(1), unorm(2), unorm(3)]
            })
            .collect(),
        ColorTargetFormat::A2B10G10R10Unorm => decode_texels(StorageImageFormat::A2B10G10R10Unorm, bytes),
        ColorTargetFormat::Rgba16Float => decode_texels(StorageImageFormat::Rgba16Float, bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba8_texels_are_decoded_in_rgba_order() {
        let decoded = decode_color_texels(ColorTargetFormat::Rgba8Unorm, &[255, 0, 51, 255, 0, 255, 0, 0]);
        assert_eq!(decoded, vec![[1.0, 0.0, 51.0 / 255.0, 1.0], [0.0, 1.0, 0.0, 0.0]]);
    }

    #[test]
    fn ten_bit_and_half_float_targets_reuse_storage_decoding() {
        let word: u32 = 1023 | (3 << 30);
        assert_eq!(
            decode_color_texels(ColorTargetFormat::A2B10G10R10Unorm, &word.to_le_bytes()),
            vec![[1.0, 0.0, 0.0, 1.0]]
        );
        let half_bytes: Vec<u8> = [0x3C00_u16, 0x0000, 0x3800, 0x3C00]
            .iter()
            .flat_map(|half| half.to_le_bytes())
            .collect();
        assert_eq!(
            decode_color_texels(ColorTargetFormat::Rgba16Float, &half_bytes),
            vec![[1.0, 0.0, 0.5, 1.0]]
        );
    }

    #[test]
    fn nonblocking_copy_helpers_validate_arguments_and_copy_rgba8_pixels() {
        let Some(context) = crate::context::test_support::gpu_context_or_skip() else {
            return;
        };
        let target = ColorTarget::new(
            &context,
            &super::super::ColorTargetDesc {
                extent: vk::Extent2D { width: 2, height: 2 },
                format: ColorTargetFormat::Rgba8Unorm,
                label: "readback-test-target",
            },
        )
        .unwrap();
        let mut readback = HostReadbackBuffer::new(&context, 16).unwrap();
        let wrong_size = HostReadbackBuffer::new(&context, 8).unwrap();
        let storage = Rgba8StorageImage::new(&context, vk::Extent2D { width: 2, height: 2 }).unwrap();
        let wrong_storage = Rgba8StorageImage::new(&context, vk::Extent2D { width: 4, height: 2 }).unwrap();

        let err = context
            .run_one_shot(|cb| target.record_copy_to_host_readback(cb, ColorTargetPreviousUse::NotUsedYet, &readback))
            .unwrap_err();
        assert!(matches!(err, GpuError::InvalidState { .. }));

        let err = context
            .run_one_shot(|cb| target.record_copy_to_host_readback(cb, ColorTargetPreviousUse::Rendered, &wrong_size))
            .unwrap_err();
        assert!(matches!(err, GpuError::InvalidArgument { .. }));

        let err = context
            .run_one_shot(|cb| {
                target.record_copy_to_rgba8_storage(cb, ColorTargetPreviousUse::Rendered, &wrong_storage)
            })
            .unwrap_err();
        assert!(matches!(err, GpuError::InvalidArgument { .. }));

        // Чистим ColorTarget известным цветом и проверяем оба пути копирования: в HostReadbackBuffer и Rgba8StorageImage.
        let run = crate::kit_test_support::run_one_shot_blocking_traced(&context, |cb| {
            target.record_prepare_for_render(
                cb,
                ColorTargetPreviousUse::NotUsedYet,
                super::super::ContentOnPrepare::Discard,
            )?;
            let pass = crate::raster::RasterPass::begin(
                &context,
                cb,
                target.attachment(),
                crate::raster::AttachmentLoad::Clear([1.0, 0.0, 51.0 / 255.0, 1.0]),
            )?;
            pass.end();
            target.record_copy_to_host_readback(cb, ColorTargetPreviousUse::Rendered, &readback)?;
            target.record_copy_to_rgba8_storage(cb, ColorTargetPreviousUse::TransferRead, &storage)
        })
        .unwrap();
        readback.mark_written_by(&run.work);
        let sealed = readback.seal(&run.proof).unwrap();
        let expected_pixel = [255_u8, 0, 51, 255];
        for px in sealed.bytes().chunks_exact(4) {
            assert_eq!(px, expected_pixel);
        }
        let storage_bytes = storage.read_back_blocking().unwrap();
        assert_eq!(storage_bytes.len(), 16);
        for px in storage_bytes.chunks_exact(4) {
            assert_eq!(px, expected_pixel);
        }
    }
}
