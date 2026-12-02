//! Адаптер карты накопления прежней формы `FrameFollowing` (`f16` на отсчёт в `DeviceBuffer`)
//! в полуразрешённую однобайтовую `ByteStorageImage` (`R8_UINT`, `W/2 × H/2`).
//!
//! Выделяется ТОЛЬКО при `allow_legacy_half_float_counts = true` (для сравнения на стенде `isp-lab`),
//! чтобы в основном пути `Anchored` / одиночных кадров адаптер не тратил ни байта памяти.

use ash::vk;
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, DescriptorResource, LocalSize};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_vulkan::quality::QualityError;

use super::common_uniforms::{create_spatial_pipeline, groups_for_extent};
use crate::shaders::blobs;

const ADAPTER_BINDINGS: [BindingKind; 2] = [
    BindingKind::ReadOnlyStorageBuffer, // 0 — HalfFloatCounts
    BindingKind::StorageImageWrite,     // 1 — byte_count_out (r8ui)
];

pub(crate) struct LegacyCountAdapter {
    pipeline: ComputePipeline,
    local: LocalSize,
    output: ByteStorageImage,
    prev_use: StorageImagePreviousUse,
}

impl LegacyCountAdapter {
    pub(crate) fn new(context: &GpuContext, cell_extent: vk::Extent2D, frame_slots: usize) -> Result<Self, GpuError> {
        let local = LocalSize::new(32, 2)?;
        local.validate_for_device(context)?;
        let pipeline = create_spatial_pipeline(
            context,
            "denoise_spatial_count_f16_to_byte",
            blobs::SPATIAL_COUNT_F16_TO_BYTE_COMP,
            &ADAPTER_BINDINGS,
            local,
            8,
            frame_slots,
        )?;
        let output = ByteStorageImage::new(context, cell_extent)?;
        Ok(Self {
            pipeline,
            local,
            output,
            prev_use: StorageImagePreviousUse::NotUsedYet,
        })
    }

    pub(crate) fn memory_bytes(&self) -> u64 {
        self.output.size_bytes()
    }

    pub(crate) fn check(&self, cell_extent: vk::Extent2D) -> Result<(), QualityError> {
        self.pipeline
            .check_dispatch_shape(8, groups_for_extent(cell_extent, self.local))?;
        Ok(())
    }

    pub(crate) fn convert(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        hf_buffer: DescriptorResource,
        plane_extent: vk::Extent2D,
    ) -> Result<DescriptorResource, QualityError> {
        let cell_extent = self.output.extent();
        let groups = groups_for_extent(cell_extent, self.local);
        self.output
            .record_prepare_for_compute_write(command_buffer, self.prev_use);
        let writes = [
            BindingWrite {
                binding: 0,
                resource: hf_buffer,
            },
            BindingWrite {
                binding: 1,
                resource: self.output.storage_binding(),
            },
        ];
        let mut push = [0u8; 8];
        push[0..4].copy_from_slice(&plane_extent.width.to_le_bytes());
        push[4..8].copy_from_slice(&plane_extent.height.to_le_bytes());
        self.pipeline.bind(slot, &writes)?;
        self.pipeline.record_dispatch(command_buffer, slot, &push, groups)?;
        self.output
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        Ok(self.output.sampled_binding())
    }

    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.pipeline.release_slot_after_fence(frame_slot)
    }
}
