//! Все compute-пайплайны GPU-совмещения; создаются один раз в конструкторе (ноль компиляций в кадре).

use gpu_vulkan::compute::{BindingKind, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;

use crate::shaders::blobs;

const PYRAMID_BASE_BINDINGS: [BindingKind; 4] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — RawInput (RAW10 или u16)
    BindingKind::ReadWriteStorageBuffer, // 1 — PyramidOut
    BindingKind::UniformBuffer,          // 2 — PyramidParams
    BindingKind::ReadWriteStorageBuffer, // 3 — NoiseHist
];

const PYRAMID_BASE_R16_BINDINGS: [BindingKind; 4] = [
    BindingKind::SampledImage,           // 0 — SampledR16 (`utexture2D`)
    BindingKind::ReadWriteStorageBuffer, // 1 — PyramidOut
    BindingKind::UniformBuffer,          // 2 — PyramidParams
    BindingKind::ReadWriteStorageBuffer, // 3 — NoiseHist
];

const DOWNSAMPLE_BINDINGS: [BindingKind; 1] = [
    BindingKind::ReadWriteStorageBuffer, // 0 — PyramidBuffer
];

const TILE_ALIGN_BINDINGS: [BindingKind; 6] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — RefPyramid
    BindingKind::ReadOnlyStorageBuffer,  // 1 — TgtPyramid
    BindingKind::UniformBuffer,          // 2 — AlignParams
    BindingKind::ReadOnlyStorageBuffer,  // 3 — TileNoise
    BindingKind::ReadWriteStorageBuffer, // 4 — TileResults
    BindingKind::ReadWriteStorageBuffer, // 5 — ResidualHist
];

/// Набор compute-пайплайнов пирамиды и уточнения плиток.
pub(crate) struct MotionPipelines {
    pub base_raw10: ComputePipeline,
    pub base_raw10_l0: ComputePipeline,
    pub base_raw10_l2: ComputePipeline,
    pub base_r16: ComputePipeline,
    pub base_r16_l0: ComputePipeline,
    pub base_r16_l2: ComputePipeline,
    pub base_u16: ComputePipeline,
    pub base_u16_l0: ComputePipeline,
    pub base_u16_l2: ComputePipeline,
    pub downsample: ComputePipeline,
    pub tile_align_lk: ComputePipeline,
    pub local_16x16: LocalSize,
}

impl MotionPipelines {
    /// Создаёт все 11 пайплайнов заранее и проверяет размеры рабочих групп на устройстве.
    pub(crate) fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, GpuError> {
        let local_16x16 = LocalSize::new(16, 16)?;
        local_16x16.validate_for_device(context)?;
        let local_128x1 = LocalSize::new(128, 1)?;
        local_128x1.validate_for_device(context)?;

        // Adreno 740 исполняет `OpExecutionModeId LocalSizeId` с обычными `OpConstant` неверно (теряет y);
        // specialization-константы 0/1 заставляют Glslang 10 выдать валидный `OpSpecConstant`.
        let spec_16x16 = [
            SpecializationConstant {
                constant_id: 0,
                value: local_16x16.x.get(),
            },
            SpecializationConstant {
                constant_id: 1,
                value: local_16x16.y.get(),
            },
        ];
        let spec_128x1 = [
            SpecializationConstant {
                constant_id: 0,
                value: local_128x1.x.get(),
            },
            SpecializationConstant {
                constant_id: 1,
                value: local_128x1.y.get(),
            },
        ];

        let make =
            |label, spirv, bindings: &[BindingKind], specialization: &[SpecializationConstant], push_bytes, slots| {
                ComputePipeline::new(
                    context,
                    &ComputePipelineDesc {
                        label,
                        spirv,
                        bindings,
                        push_constant_bytes: push_bytes,
                        specialization,
                        frame_slots: slots,
                    },
                )
            };

        let make_base = |label, spirv, bindings| make(label, spirv, bindings, &spec_16x16, 0, frame_slots);

        Ok(Self {
            base_raw10: make_base(
                "motion-pyr-base-raw10",
                blobs::PYRAMID_BASE_RAW10_COMP,
                &PYRAMID_BASE_BINDINGS,
            )?,
            base_raw10_l0: make_base(
                "motion-pyr-base-raw10-l0",
                blobs::PYRAMID_BASE_RAW10_L0_COMP,
                &PYRAMID_BASE_BINDINGS,
            )?,
            base_raw10_l2: make_base(
                "motion-pyr-base-raw10-l2",
                blobs::PYRAMID_BASE_RAW10_L2_COMP,
                &PYRAMID_BASE_BINDINGS,
            )?,
            base_r16: make_base(
                "motion-pyr-base-r16",
                blobs::PYRAMID_BASE_R16_COMP,
                &PYRAMID_BASE_R16_BINDINGS,
            )?,
            base_r16_l0: make_base(
                "motion-pyr-base-r16-l0",
                blobs::PYRAMID_BASE_R16_L0_COMP,
                &PYRAMID_BASE_R16_BINDINGS,
            )?,
            base_r16_l2: make_base(
                "motion-pyr-base-r16-l2",
                blobs::PYRAMID_BASE_R16_L2_COMP,
                &PYRAMID_BASE_R16_BINDINGS,
            )?,
            base_u16: make_base(
                "motion-pyr-base-u16",
                blobs::PYRAMID_BASE_U16_COMP,
                &PYRAMID_BASE_BINDINGS,
            )?,
            base_u16_l0: make_base(
                "motion-pyr-base-u16-l0",
                blobs::PYRAMID_BASE_U16_L0_COMP,
                &PYRAMID_BASE_BINDINGS,
            )?,
            base_u16_l2: make_base(
                "motion-pyr-base-u16-l2",
                blobs::PYRAMID_BASE_U16_L2_COMP,
                &PYRAMID_BASE_BINDINGS,
            )?,
            downsample: make(
                "motion-pyr-downsample",
                blobs::PYRAMID_DOWNSAMPLE_COMP,
                &DOWNSAMPLE_BINDINGS,
                &spec_16x16,
                80,
                frame_slots,
            )?,
            // Два слота дескрипторов на кадр: 2*slot для 1-й ступени, 2*slot + 1 для 2-й ступени
            // (один VkPipeline для обеих ступеней в одном командном буфере).
            tile_align_lk: make(
                "motion-tile-align-lk",
                blobs::TILE_ALIGN_LK_COMP,
                &TILE_ALIGN_BINDINGS,
                &spec_128x1,
                0,
                frame_slots * 2,
            )?,
            local_16x16,
        })
    }

    /// Освобождает дескрипторы слота после сигнала fence.
    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.base_raw10.release_slot_after_fence(frame_slot)?;
        self.base_raw10_l0.release_slot_after_fence(frame_slot)?;
        self.base_raw10_l2.release_slot_after_fence(frame_slot)?;
        self.base_r16.release_slot_after_fence(frame_slot)?;
        self.base_r16_l0.release_slot_after_fence(frame_slot)?;
        self.base_r16_l2.release_slot_after_fence(frame_slot)?;
        self.base_u16.release_slot_after_fence(frame_slot)?;
        self.base_u16_l0.release_slot_after_fence(frame_slot)?;
        self.base_u16_l2.release_slot_after_fence(frame_slot)?;
        self.downsample.release_slot_after_fence(frame_slot)?;
        self.tile_align_lk.release_slot_after_fence(frame_slot * 2)?;
        self.tile_align_lk.release_slot_after_fence(frame_slot * 2 + 1)
    }

    /// Число пайплайнов (для тестов и отчёта).
    pub const COUNT: usize = 11;
}
