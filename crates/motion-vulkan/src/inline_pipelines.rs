//! Предкомпилированные compute-пайплайны встроенного GPU-совмещения (`motion-vulkan` 09).

use gpu_vulkan::compute::{BindingKind, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;

use crate::shaders::blobs;

const PYRAMID_CELL_DN_BINDINGS: [BindingKind; 4] = [
    BindingKind::SampledImage,           // 0 — cell_dn_tex (`current_dn` / `values_dn`)
    BindingKind::ReadWriteStorageBuffer, // 1 — PyramidOut
    BindingKind::UniformBuffer,          // 2 — PyramidParams
    BindingKind::ReadWriteStorageBuffer, // 3 — NoiseHist
];

const DOWNSAMPLE_BINDINGS: [BindingKind; 1] = [BindingKind::ReadWriteStorageBuffer];

const NOISE_HIST_BINDINGS: [BindingKind; 5] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — HistIn
    BindingKind::ReadOnlyStorageBuffer,  // 1 — AnchorNoiseIn
    BindingKind::ReadWriteStorageBuffer, // 2 — AnchorNoiseOut
    BindingKind::ReadWriteStorageBuffer, // 3 — TileNoiseOut
    BindingKind::ReadWriteStorageBuffer, // 4 — AnchorStateBuf
];

const TILE_ALIGN_BINDINGS: [BindingKind; 6] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — RefPyramid
    BindingKind::ReadOnlyStorageBuffer,  // 1 — TgtPyramid
    BindingKind::UniformBuffer,          // 2 — AlignParams
    BindingKind::ReadOnlyStorageBuffer,  // 3 — TileNoise
    BindingKind::ReadWriteStorageBuffer, // 4 — TileResults
    BindingKind::ReadWriteStorageBuffer, // 5 — ResidualHist
];

const TILE_SOLVE_BINDINGS: [BindingKind; 5] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — TileResults
    BindingKind::UniformBuffer,          // 1 — SolveParams
    BindingKind::ReadWriteStorageBuffer, // 2 — FusedFrameOut
    BindingKind::ReadWriteStorageBuffer, // 3 — SolveDiagOut
    BindingKind::ReadWriteStorageBuffer, // 4 — AnchorStateBuf
];

/// Пять compute-пайплайнов встроенного выравнивания (0 компиляций в кадре).
pub(crate) struct InlinePipelines {
    pub base_cell_dn_l2: ComputePipeline,
    pub downsample: ComputePipeline,
    pub tile_noise_from_hist: ComputePipeline,
    pub tile_align_lk: ComputePipeline,
    pub tile_solve_homography: ComputePipeline,
    pub local_16x16: LocalSize,
}

impl InlinePipelines {
    pub(crate) fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, GpuError> {
        let local_16x16 = LocalSize::new(16, 16)?;
        local_16x16.validate_for_device(context)?;
        let local_128x1 = LocalSize::new(128, 1)?;
        local_128x1.validate_for_device(context)?;
        let local_256x1 = LocalSize::new(256, 1)?;
        local_256x1.validate_for_device(context)?;

        let specs = |sz: LocalSize| {
            [
                SpecializationConstant {
                    constant_id: 0,
                    value: sz.x.get(),
                },
                SpecializationConstant {
                    constant_id: 1,
                    value: sz.y.get(),
                },
            ]
        };

        let make = |label, spirv, bindings: &[BindingKind], sz: LocalSize, push_constant_bytes| {
            let spec = specs(sz);
            ComputePipeline::new(
                context,
                &ComputePipelineDesc {
                    label,
                    spirv,
                    bindings,
                    push_constant_bytes,
                    specialization: &spec,
                    frame_slots,
                },
            )
        };

        Ok(Self {
            base_cell_dn_l2: make(
                "motion-inline-pyr-cell-dn-l2",
                blobs::PYRAMID_BASE_CELL_DN_L2_COMP,
                &PYRAMID_CELL_DN_BINDINGS,
                local_16x16,
                0,
            )?,
            downsample: make(
                "motion-inline-pyr-downsample",
                blobs::PYRAMID_DOWNSAMPLE_COMP,
                &DOWNSAMPLE_BINDINGS,
                local_16x16,
                80,
            )?,
            tile_noise_from_hist: make(
                "motion-inline-tile-noise-hist",
                blobs::TILE_NOISE_FROM_HIST_COMP,
                &NOISE_HIST_BINDINGS,
                local_256x1,
                16,
            )?,
            tile_align_lk: make(
                "motion-inline-tile-align-lk",
                blobs::TILE_ALIGN_LK_COMP,
                &TILE_ALIGN_BINDINGS,
                local_128x1,
                0,
            )?,
            tile_solve_homography: make(
                "motion-inline-tile-solve",
                blobs::TILE_SOLVE_HOMOGRAPHY_COMP,
                &TILE_SOLVE_BINDINGS,
                local_128x1,
                0,
            )?,
            local_16x16,
        })
    }

    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.base_cell_dn_l2.release_slot_after_fence(frame_slot)?;
        self.downsample.release_slot_after_fence(frame_slot)?;
        self.tile_noise_from_hist.release_slot_after_fence(frame_slot)?;
        self.tile_align_lk.release_slot_after_fence(frame_slot)?;
        self.tile_solve_homography.release_slot_after_fence(frame_slot)
    }
}
