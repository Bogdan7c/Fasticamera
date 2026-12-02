//! Пайплайны опорной памяти (`pack`, `restart`, `update` × 3 выборки, `output` × 3 выборки).
//! Все 8 пайплайнов создаются один раз в `TemporalDenoiser::new`.

use denoise_model::HistorySampler;
use gpu_vulkan::compute::{
    BindingKind, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use isp_vulkan::plane_meaning::PlaneMeaningBindings;

use crate::ablation::TemporalAblation;
use crate::shaders::blobs;

/// Внутренний размер плитки вывода на одну рабочую группу 16×16 в `temporal_anchor_update.comp`.
pub(crate) const UPDATE_SHARED_TILE: u32 = 14;

const PACK_AND_RESTART_BINDINGS: [BindingKind; 6] = [
    BindingKind::ReadOnlyStorageBuffer, // 0 — plane_in
    BindingKind::StorageImageWrite,     // 1 — current_dn / memory_out (rgba16f)
    BindingKind::StorageImageWrite,     // 2 — current_flags / count_out (r8ui)
    BindingKind::UniformBuffer,         // 3 — AnchoredFrame
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

const UPDATE_BINDINGS: [BindingKind; 7] = [
    BindingKind::SampledImage,         // 0 — memory_in_tex (texture2D, texelFetch)
    BindingKind::SampledImage,         // 1 — count_in_tex (utexture2D)
    BindingKind::CombinedImageSampler, // 2 — current_dn_tex (sampler2D, TMU)
    BindingKind::SampledImage,         // 3 — current_flags_tex (utexture2D)
    BindingKind::StorageImageWrite,    // 4 — memory_out (rgba16f)
    BindingKind::StorageImageWrite,    // 5 — count_out (r8ui)
    BindingKind::UniformBuffer,        // 6 — AnchoredFrame
];

const OUTPUT_BINDINGS: [BindingKind; 8] = [
    BindingKind::ReadWriteStorageBuffer, // 0 — plane_out (InPlace)
    BindingKind::CombinedImageSampler,   // 1 — memory_tex (sampler2D, TMU)
    BindingKind::SampledImage,           // 2 — count_tex (utexture2D)
    BindingKind::SampledImage,           // 3 — current_flags_tex (utexture2D)
    BindingKind::UniformBuffer,          // 4 — AnchoredFrame
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
    BindingKind::StorageImageWrite, // 7 — frame_count_out (r8ui, координаты текущего кадра)
];

pub(crate) mod pack_binding {
    pub const PLANE_IN: u32 = 0;
    pub const IMAGE_OUT: u32 = 1;
    pub const BYTE_OUT: u32 = 2;
    pub const FRAME: u32 = 3;
    pub const MEANING: u32 = 4;
    pub const LENS_SHADING: u32 = 5;
}

pub(crate) mod update_binding {
    pub const MEMORY_IN: u32 = 0;
    pub const COUNT_IN: u32 = 1;
    pub const CURRENT_DN: u32 = 2;
    pub const CURRENT_FLAGS: u32 = 3;
    pub const MEMORY_OUT: u32 = 4;
    pub const COUNT_OUT: u32 = 5;
    pub const FRAME: u32 = 6;
}

pub(crate) mod output_binding {
    pub const PLANE_OUT: u32 = 0;
    pub const MEMORY_IN: u32 = 1;
    pub const COUNT_IN: u32 = 2;
    pub const CURRENT_FLAGS: u32 = 3;
    pub const FRAME: u32 = 4;
    pub const MEANING: u32 = 5;
    pub const LENS_SHADING: u32 = 6;
    pub const FRAME_COUNT_OUT: u32 = 7;
}

/// Все пайплайны опорной памяти.
pub(crate) struct AnchoredPipelines {
    pub pack: ComputePipeline,
    pub restart: ComputePipeline,
    pub update: [ComputePipeline; 3],
    pub output: [ComputePipeline; 3],
    pub wide_local: LocalSize,
    pub update_uses_shared_tile: bool,
}

impl AnchoredPipelines {
    /// Число пайплайнов: `pack` + `restart` + 3 `update` + 3 `output` = 8 (как у `TemporalPipelines`).
    pub(crate) const COUNT: usize = 2 + 3 + 3;

    pub(crate) fn new(context: &GpuContext, frame_slots: usize, ablation: TemporalAblation) -> Result<Self, GpuError> {
        let wide_local = LocalSize::new(32, 2)?;
        wide_local.validate_for_device(context)?;

        let update_uses_shared_tile = ablation != TemporalAblation::AnchorNoPatch3x3;
        let (update_spirv, update_local) = if update_uses_shared_tile {
            let shared_local = LocalSize::new(16, 16)?;
            shared_local.validate_for_device(context)?;
            (blobs::TEMPORAL_ANCHOR_UPDATE_COMP, shared_local)
        } else {
            (blobs::TEMPORAL_ABLATION_ANCHOR_UPDATE_NO_PATCH_COMP, wide_local)
        };

        let pack = create(
            context,
            "denoise-anchor-pack",
            blobs::TEMPORAL_ANCHOR_PACK_COMP,
            &PACK_AND_RESTART_BINDINGS,
            wide_local,
            &[],
            frame_slots,
        )?;
        let restart = create(
            context,
            "denoise-anchor-restart",
            blobs::TEMPORAL_ANCHOR_RESTART_COMP,
            &PACK_AND_RESTART_BINDINGS,
            wide_local,
            &[],
            frame_slots,
        )?;
        let [u0, u1, u2] = [
            HistorySampler::Nearest,
            HistorySampler::Bilinear,
            HistorySampler::CatmullRom,
        ]
        .map(|sampler| {
            create(
                context,
                "denoise-anchor-update",
                update_spirv,
                &UPDATE_BINDINGS,
                update_local,
                &[SpecializationConstant {
                    constant_id: 2,
                    value: sampler_slot(sampler) as u32,
                }],
                frame_slots,
            )
        });
        let [o0, o1, o2] = [
            HistorySampler::Nearest,
            HistorySampler::Bilinear,
            HistorySampler::CatmullRom,
        ]
        .map(|sampler| {
            create(
                context,
                "denoise-anchor-output",
                blobs::TEMPORAL_ANCHOR_OUTPUT_COMP,
                &OUTPUT_BINDINGS,
                wide_local,
                &[SpecializationConstant {
                    constant_id: 2,
                    value: sampler_slot(sampler) as u32,
                }],
                frame_slots,
            )
        });
        Ok(Self {
            pack,
            restart,
            update: [u0?, u1?, u2?],
            output: [o0?, o1?, o2?],
            wide_local,
            update_uses_shared_tile,
        })
    }

    pub(crate) fn wide_groups(&self, cells: (u32, u32)) -> WorkgroupCount {
        WorkgroupCount::covering(cells.0, cells.1, self.wide_local)
    }

    pub(crate) fn update_groups(&self, cells: (u32, u32)) -> WorkgroupCount {
        if self.update_uses_shared_tile {
            WorkgroupCount {
                x: cells.0.div_ceil(UPDATE_SHARED_TILE),
                y: cells.1.div_ceil(UPDATE_SHARED_TILE),
                z: 1,
            }
        } else {
            self.wide_groups(cells)
        }
    }

    pub(crate) fn update_pipeline(&self, sampler: HistorySampler) -> &ComputePipeline {
        &self.update[sampler_slot(sampler)]
    }

    pub(crate) fn update_pipeline_mut(&mut self, sampler: HistorySampler) -> &mut ComputePipeline {
        &mut self.update[sampler_slot(sampler)]
    }

    pub(crate) fn output_pipeline(&self, sampler: HistorySampler) -> &ComputePipeline {
        &self.output[sampler_slot(sampler)]
    }

    pub(crate) fn output_pipeline_mut(&mut self, sampler: HistorySampler) -> &mut ComputePipeline {
        &mut self.output[sampler_slot(sampler)]
    }

    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.pack.release_slot_after_fence(frame_slot)?;
        self.restart.release_slot_after_fence(frame_slot)?;
        for pipeline in self.update.iter().chain(&self.output) {
            pipeline.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }
}

fn sampler_slot(sampler: HistorySampler) -> usize {
    match sampler {
        HistorySampler::Nearest => 0,
        HistorySampler::Bilinear => 1,
        HistorySampler::CatmullRom => 2,
    }
}

fn create(
    context: &GpuContext,
    label: &'static str,
    spirv: &[u8],
    bindings: &[BindingKind],
    local: LocalSize,
    extra: &[SpecializationConstant],
    frame_slots: usize,
) -> Result<ComputePipeline, GpuError> {
    let mut specialization = vec![
        SpecializationConstant {
            constant_id: 0,
            value: local.x.get(),
        },
        SpecializationConstant {
            constant_id: 1,
            value: local.y.get(),
        },
    ];
    specialization.extend_from_slice(extra);
    ComputePipeline::new(
        context,
        &ComputePipelineDesc {
            label,
            spirv,
            bindings,
            push_constant_bytes: 0,
            specialization: &specialization,
            frame_slots,
        },
    )
}
