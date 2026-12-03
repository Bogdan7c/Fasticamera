//! Проверка `ByteStorageImage::nearest_sampler_binding()` + `BindingKind::CombinedNearestSampler`
//! с одноинструкционным `textureGather(usampler2D, uv, 0)` на `R8_UINT` под полной validation.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod common;

use ash::vk;
use common::{assert_no_validation_errors, gpu_context_or_skip};
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, WorkgroupCount};
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::shaders::blobs;
use gpu_vulkan::storage_image::StorageImagePreviousUse;

#[test]
fn byte_storage_image_texture_gather_reads_exact_2x2_footprint_without_vvl_errors() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let (w, h) = (8_u32, 6_u32);
    let extent = vk::Extent2D { width: w, height: h };

    let byte_img = ByteStorageImage::new(&context, extent).unwrap();
    let local = LocalSize::new(4, 4).unwrap();
    let write_pipe = ComputePipeline::new(
        &context,
        &ComputePipelineDesc {
            label: "test-byte-write",
            spirv: blobs::KIT_TEST_BYTE_WRITE_COMP,
            bindings: &[BindingKind::StorageImageWrite],
            push_constant_bytes: 0,
            specialization: &[
                gpu_vulkan::compute::SpecializationConstant {
                    constant_id: 0,
                    value: local.x.get(),
                },
                gpu_vulkan::compute::SpecializationConstant {
                    constant_id: 1,
                    value: local.y.get(),
                },
            ],
            frame_slots: 1,
        },
    )
    .unwrap();
    let gather_pipe = ComputePipeline::new(
        &context,
        &ComputePipelineDesc {
            label: "test-byte-gather",
            spirv: blobs::KIT_TEST_BYTE_GATHER_COMP,
            bindings: &[BindingKind::CombinedNearestSampler, BindingKind::ReadWriteStorageBuffer],
            push_constant_bytes: 0,
            specialization: &[
                gpu_vulkan::compute::SpecializationConstant {
                    constant_id: 0,
                    value: local.x.get(),
                },
                gpu_vulkan::compute::SpecializationConstant {
                    constant_id: 1,
                    value: local.y.get(),
                },
            ],
            frame_slots: 1,
        },
    )
    .unwrap();

    let out_bytes = u64::from(w * h) * 16;
    let out_dev = DeviceBuffer::new(&context, out_bytes).unwrap();

    let mut write_pipe = write_pipe;
    let mut gather_pipe = gather_pipe;
    write_pipe
        .bind(
            0,
            &[BindingWrite {
                binding: 0,
                resource: byte_img.storage_binding(),
            }],
        )
        .unwrap();
    gather_pipe
        .bind(
            0,
            &[
                BindingWrite {
                    binding: 0,
                    resource: byte_img.nearest_sampler_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: out_dev.read_write_binding(),
                },
            ],
        )
        .unwrap();

    let groups = WorkgroupCount::covering(w, h, local);
    run_one_shot_blocking(&context, |cb| {
        byte_img.record_prepare_for_compute_write(cb, StorageImagePreviousUse::NotUsedYet);
        write_pipe.record_dispatch(cb, 0, &[], groups)?;
        byte_img.record_compute_write_to_sampled_read(cb, ConsumerStage::Compute);
        gather_pipe.record_dispatch(cb, 0, &[], groups)?;
        Ok(())
    })
    .unwrap();

    let raw = out_dev.read_back_blocking().unwrap();
    let texel = |x: i32, y: i32| -> u32 {
        let cx = x.clamp(0, w as i32 - 1) as u32;
        let cy = y.clamp(0, h as i32 - 1) as u32;
        cy * 16 + cx
    };
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let idx = (y as usize * w as usize + x as usize) * 16;
            let got = [
                u32::from_le_bytes(raw[idx..idx + 4].try_into().unwrap()),
                u32::from_le_bytes(raw[idx + 4..idx + 8].try_into().unwrap()),
                u32::from_le_bytes(raw[idx + 8..idx + 12].try_into().unwrap()),
                u32::from_le_bytes(raw[idx + 12..idx + 16].try_into().unwrap()),
            ];
            // Порядок компонент Vulkan textureGather: (0,1), (1,1), (1,0), (0,0) вокруг точки (x+1, y+1).
            let expected = [texel(x, y + 1), texel(x + 1, y + 1), texel(x + 1, y), texel(x, y)];
            assert_eq!(got, expected, "неверный gather в ({x}, {y})");
        }
    }

    drop(out_dev);
    drop(gather_pipe);
    drop(write_pipe);
    drop(byte_img);
    assert_eq!(context.live_objects(), baseline);
    assert_no_validation_errors(&context);
}
