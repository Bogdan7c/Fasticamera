//! Функциональные тесты [`Lut3dImage`] на реальном GPU (RADV, полная validation):
//! запекание в compute, барьеры перепекания, трилинейная выборка TMU и отсутствие утечек.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение сообщает о провале"
)]

mod common;

use common::{assert_no_validation_errors, gpu_context_or_skip};
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::lut3d_image::Lut3dImage;
use gpu_vulkan::shaders::blobs;
use gpu_vulkan::storage_image::StorageImagePreviousUse;

#[test]
fn lut3d_image_bakes_samples_trilinearly_and_rebakes_cleanly() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    {
        let grid_size = 9_u32;
        let lut = Lut3dImage::new(&context, grid_size).unwrap();
        assert_eq!(lut.grid_size(), grid_size);
        assert_eq!(lut.size_bytes(), 9 * 9 * 9 * 8);

        let local_write = LocalSize::new(4, 4).unwrap();
        let mut bake_pipe = ComputePipeline::new(
            &context,
            &ComputePipelineDesc {
                label: "test-lut3d-bake",
                spirv: blobs::KIT_TEST_LUT3D_WRITE_COMP,
                bindings: &[BindingKind::StorageImageWrite],
                push_constant_bytes: 8,
                specialization: &[
                    SpecializationConstant {
                        constant_id: 0,
                        value: local_write.x.get(),
                    },
                    SpecializationConstant {
                        constant_id: 1,
                        value: local_write.y.get(),
                    },
                ],
                frame_slots: 1,
            },
        )
        .unwrap();
        bake_pipe
            .bind(
                0,
                &[BindingWrite {
                    binding: 0,
                    resource: lut.storage_binding(),
                }],
            )
            .unwrap();

        let query_points: [[f32; 4]; 6] = [
            [0.0, 0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0, 0.0],
            [0.5, 0.25, 0.75, 0.0],
            [0.125, 0.375, 0.625, 0.0],
            [0.0625, 0.3125, 0.9375, 0.0], // строго между узлами решётки (9-1=8 шагов по 0.125)
            [0.9, 0.1, 0.5, 0.0],
        ];
        let query_bytes: Vec<u8> = query_points
            .iter()
            .flat_map(|q| q.iter().flat_map(|v| v.to_ne_bytes()))
            .collect();
        let mut queries_buf =
            HostBuffer::new(&context, query_bytes.len() as u64, HostBufferUsage::ReadOnlyStorage).unwrap();
        queries_buf.write_bytes(0, &query_bytes).unwrap();
        let results_buf =
            HostBuffer::new(&context, query_bytes.len() as u64, HostBufferUsage::ReadWriteStorage).unwrap();

        let mut sample_pipe = ComputePipeline::new(
            &context,
            &ComputePipelineDesc {
                label: "test-lut3d-sample",
                spirv: blobs::KIT_TEST_LUT3D_SAMPLE_COMP,
                bindings: &[
                    BindingKind::CombinedImageSampler,
                    BindingKind::ReadOnlyStorageBuffer,
                    BindingKind::ReadWriteStorageBuffer,
                ],
                push_constant_bytes: 8,
                specialization: &[
                    SpecializationConstant {
                        constant_id: 0,
                        value: 8,
                    },
                    SpecializationConstant {
                        constant_id: 1,
                        value: 1,
                    },
                ],
                frame_slots: 1,
            },
        )
        .unwrap();
        sample_pipe
            .bind(
                0,
                &[
                    BindingWrite {
                        binding: 0,
                        resource: lut.sampled_binding(),
                    },
                    BindingWrite {
                        binding: 1,
                        resource: queries_buf.binding(),
                    },
                    BindingWrite {
                        binding: 2,
                        resource: results_buf.binding(),
                    },
                ],
            )
            .unwrap();

        let run_pass =
            |previous: StorageImagePreviousUse, bias: f32, bake_p: &ComputePipeline, samp_p: &ComputePipeline| {
                let mut bake_push = Vec::with_capacity(8);
                bake_push.extend_from_slice(&grid_size.to_ne_bytes());
                bake_push.extend_from_slice(&bias.to_ne_bytes());
                let mut samp_push = Vec::with_capacity(8);
                samp_push.extend_from_slice(&(query_points.len() as u32).to_ne_bytes());
                samp_push.extend_from_slice(&grid_size.to_ne_bytes());
                run_one_shot_blocking(&context, |cb| {
                    lut.record_prepare_for_compute_write(cb, previous);
                    bake_p.record_dispatch(
                        cb,
                        0,
                        &bake_push,
                        WorkgroupCount {
                            x: grid_size.div_ceil(4),
                            y: grid_size.div_ceil(4),
                            z: grid_size,
                        },
                    )?;
                    lut.record_compute_write_to_sampled_read(cb, ConsumerStage::Compute);
                    samp_p.record_dispatch(cb, 0, &samp_push, WorkgroupCount { x: 1, y: 1, z: 1 })
                })
                .unwrap();
                bake_p.release_slot_after_fence(0).unwrap();
                samp_p.release_slot_after_fence(0).unwrap();

                let raw = results_buf.read_bytes(0, query_bytes.len()).unwrap();
                let mut out = Vec::with_capacity(query_points.len());
                for chunk in raw.chunks_exact(16) {
                    out.push([
                        f32::from_ne_bytes(chunk[0..4].try_into().unwrap()),
                        f32::from_ne_bytes(chunk[4..8].try_into().unwrap()),
                        f32::from_ne_bytes(chunk[8..12].try_into().unwrap()),
                        f32::from_ne_bytes(chunk[12..16].try_into().unwrap()),
                    ]);
                }
                out
            };

        // 1. Первичное запекание (bias = 0.0).
        let out0 = run_pass(StorageImagePreviousUse::NotUsedYet, 0.0, &bake_pipe, &sample_pipe);
        for (q, actual) in query_points.iter().zip(out0.iter()) {
            for c in 0..3 {
                assert!((actual[c] - q[c]).abs() < 4e-3, "pass0 q={q:?} actual={actual:?} c={c}");
            }
            assert!((actual[3] - 1.0).abs() < 4e-3);
        }

        // 2. Перепекание после SampledRead (bias = 0.5).
        let out1 = run_pass(
            StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
            0.5,
            &bake_pipe,
            &sample_pipe,
        );
        for (q, actual) in query_points.iter().zip(out1.iter()) {
            for c in 0..3 {
                assert!(
                    (actual[c] - (q[c] + 0.5)).abs() < 4e-3,
                    "pass1 rebake q={q:?} actual={actual:?} c={c}"
                );
            }
        }

        // Неверный размер решётки отвергается до создания объектов.
        assert!(matches!(
            Lut3dImage::new(&context, 1),
            Err(GpuError::InvalidArgument { .. })
        ));
    }
    assert_eq!(context.live_objects(), baseline, "все 3D-LUT объекты освобождены");
    assert_no_validation_errors(&context);
}
