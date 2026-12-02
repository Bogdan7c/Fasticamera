//! Compute-пайплайн коррекции горячих, холодных и статических пикселей (`hot_pixel_correct.comp`).

use gpu_vulkan::compute::{
    BindingKind, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use isp_vulkan::plane_meaning::PlaneMeaningBindings;

use crate::shaders::blobs;

const BINDINGS: [BindingKind; 6] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — plane_in
    BindingKind::ReadWriteStorageBuffer, // 1 — plane_out
    BindingKind::ReadOnlyStorageBuffer,  // 2 — static defect bitmask
    BindingKind::UniformBuffer,          // 3 — HotPixelFrame
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

pub(crate) mod binding {
    pub const PLANE_IN: u32 = 0;
    pub const PLANE_OUT: u32 = 1;
    pub const STATIC_MASK: u32 = 2;
    pub const FRAME: u32 = 3;
    pub const MEANING: u32 = 4;
    pub const LENS_SHADING: u32 = 5;
}

pub(crate) struct HotPixelPipelines {
    pub pipeline: ComputePipeline,
    pub local: LocalSize,
}

impl HotPixelPipelines {
    pub(crate) fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, GpuError> {
        let local = LocalSize::new(32, 2)?;
        local.validate_for_device(context)?;
        let specialization = [
            SpecializationConstant {
                constant_id: 0,
                value: local.x.get(),
            },
            SpecializationConstant {
                constant_id: 1,
                value: local.y.get(),
            },
        ];
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "denoise_hot_pixel_correct",
                spirv: blobs::HOT_PIXEL_CORRECT_COMP,
                bindings: &BINDINGS,
                push_constant_bytes: 0,
                specialization: &specialization,
                frame_slots,
            },
        )?;
        Ok(Self { pipeline, local })
    }

    pub(crate) fn groups(&self, cell_width: u32, cell_height: u32) -> WorkgroupCount {
        WorkgroupCount::covering(cell_width, cell_height, self.local)
    }

    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.pipeline.release_slot_after_fence(frame_slot)
    }
}
