//! Пайплайны слитого шумодава (`FusedDenoiser`). Все создаются один раз в [`FusedDenoiser::new`].

use denoise_model::HistorySampler;
use gpu_vulkan::compute::{
    BindingKind, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use isp_vulkan::plane_meaning::PlaneMeaningBindings;
use isp_vulkan::quality::QualityError;
use isp_vulkan::viewfinder::{AwbGroupLayout, FrontPassAwbMode, PreviewSamplingMode};

use super::FusedPipelineProfile;
use super::spatial_pipelines::SpatialModeSet;
use crate::shaders::blobs;

// Проход 1 плоскости и поиск горячих пикселей без SLM: 32×2 (1 волна Adreno).
// Прямой проход 1a RAW: 32×4 (как ViewfinderFrontPass, слитное чтение RAW10 + AWB).
// Перенос во времени (3a): 32×2 без SLM; update: 16×16 (14×14 плитка); spatial (3b): 16×16 (`uvec2` + `mediump` SLM).
pub(crate) const PASS1_PLANE_WG_X: u32 = 32;
pub(crate) const PASS1_PLANE_WG_Y: u32 = 2;
pub(crate) const PASS1_RAW_WG_X: u32 = 32;
pub(crate) const PASS1_RAW_WG_Y: u32 = 4;
pub(crate) const HOT_APPLY_GROUPS: WorkgroupCount = WorkgroupCount { x: 16, y: 1, z: 1 };
pub(crate) const UPDATE_WG_SIZE: u32 = 16;
pub(crate) const UPDATE_SHARED_TILE: u32 = 14;
pub(crate) const TEMPORAL_OUT_WG_X: u32 = 32;
pub(crate) const TEMPORAL_OUT_WG_Y: u32 = 2;
pub(crate) const SPATIAL_WG_SIZE: u32 = 16;

const SAMPLER_CONSTANT_ID: u32 = 2;
const AWB_LAYOUT_CONSTANT_ID: u32 = 2;

const PLANE_HOT_PACK_BINDINGS: [BindingKind; 8] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::StorageImageWrite,
    BindingKind::StorageImageWrite,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

pub(super) const HOT_DETECT_BINDINGS: [BindingKind; 7] = [
    BindingKind::SampledImage,
    BindingKind::SampledImage,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadWriteStorageBuffer,
    BindingKind::UniformBuffer,
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

const HOT_APPLY_BINDINGS: [BindingKind; 5] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::StorageImageWrite,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
];

pub(super) const UPDATE_BINDINGS: [BindingKind; 7] = [
    BindingKind::CombinedImageSampler,
    BindingKind::SampledImage,
    BindingKind::CombinedImageSampler,
    BindingKind::CombinedNearestSampler,
    BindingKind::StorageImageWrite,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
];

pub(super) const fn temporal_out_bindings(plane_out: bool) -> [BindingKind; 9] {
    [
        if plane_out {
            BindingKind::ReadWriteStorageBuffer
        } else {
            BindingKind::StorageImageWrite
        },
        BindingKind::CombinedImageSampler,
        BindingKind::SampledImage,
        BindingKind::SampledImage,
        BindingKind::SampledImage,
        BindingKind::UniformBuffer,
        PlaneMeaningBindings::PARAMETERS_KIND,
        PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
        BindingKind::StorageImageWrite,
    ]
}

pub(crate) const fn spatial_bindings(plane_out: bool) -> [BindingKind; 7] {
    [
        if plane_out {
            BindingKind::ReadWriteStorageBuffer
        } else {
            BindingKind::StorageImageWrite
        },
        BindingKind::SampledImage,
        BindingKind::SampledImage,
        BindingKind::SampledImage,
        BindingKind::UniformBuffer,
        PlaneMeaningBindings::PARAMETERS_KIND,
        PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
    ]
}

pub(crate) mod plane_hot_binding {
    pub const PLANE_IN: u32 = 0;
    pub const CURRENT_DN_OUT: u32 = 1;
    pub const CURRENT_FLAGS_OUT: u32 = 2;
    pub const MEMORY_OUT: u32 = 3;
    pub const COUNT_OUT: u32 = 4;
    pub const FRAME: u32 = 5;
    pub const MEANING: u32 = 6;
    pub const LENS_SHADING: u32 = 7;
}

pub(crate) mod raw_hot_binding {
    pub const SOURCE: u32 = 0;
    pub const FRONT_PARAMS: u32 = 1;
    pub const CURRENT_DN_OUT: u32 = 2;
    pub const CURRENT_FLAGS_OUT: u32 = 3;
    pub const MEMORY_OUT: u32 = 4;
    pub const COUNT_OUT: u32 = 5;
    pub const FRAME: u32 = 6;
    pub const LENS_SHADING: u32 = 7;
    pub const AWB_TILES: u32 = 8;
}

pub(crate) mod hot_detect_binding {
    pub const DN_IN: u32 = 0;
    pub const FLAGS_IN: u32 = 1;
    pub const STATIC_MASK: u32 = 2;
    pub const PATCH_LIST: u32 = 3;
    pub const FRAME: u32 = 4;
    pub const MEANING: u32 = 5;
    pub const LENS_SHADING: u32 = 6;
}

pub(crate) mod hot_apply_binding {
    pub const PATCH_LIST: u32 = 0;
    pub const TARGET_DN_OUT: u32 = 1;
    pub const CURRENT_FLAGS_OUT: u32 = 2;
    pub const COUNT_OUT: u32 = 3;
    pub const FRAME: u32 = 4;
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
    pub const TARGET_OUT: u32 = 0;
    pub const MEMORY_IN: u32 = 1;
    pub const COUNT_IN: u32 = 2;
    pub const CURRENT_DN: u32 = 3;
    pub const CURRENT_FLAGS: u32 = 4;
    pub const FRAME: u32 = 5;
    pub const MEANING: u32 = 6;
    pub const LENS_SHADING: u32 = 7;
    pub const FRAME_COUNT_OUT: u32 = 8;
}

pub(crate) mod spatial_binding {
    pub const TARGET_OUT: u32 = 0;
    pub const TEMPORAL_DN_IN: u32 = 1;
    pub const FRAME_COUNT_IN: u32 = 2;
    pub const CURRENT_FLAGS_IN: u32 = 3;
    pub const FRAME: u32 = 4;
    pub const MEANING: u32 = 5;
    pub const LENS_SHADING: u32 = 6;
}

struct RawHotPackVariantSet {
    raw10: ComputePipeline,
    raw16: ComputePipeline,
    raw10_awb_single: ComputePipeline,
    raw10_awb_general: ComputePipeline,
    raw16_awb_single: ComputePipeline,
    raw16_awb_general: ComputePipeline,
}

impl RawHotPackVariantSet {
    fn new(
        context: &GpuContext,
        frame_slots: usize,
        prefix: &'static str,
        raw10_spirv: &'static [u8],
        raw16_spirv: &'static [u8],
        raw10_awb_spirv: &'static [u8],
        raw16_awb_spirv: &'static [u8],
    ) -> Result<Self, GpuError> {
        let make =
            |suffix: &'static str, spirv: &'static [u8], source: BindingKind, awb_layout: Option<AwbGroupLayout>| {
                let mut bindings = vec![
                    source,
                    BindingKind::UniformBuffer,
                    BindingKind::StorageImageWrite,
                    BindingKind::StorageImageWrite,
                    BindingKind::StorageImageWrite,
                    BindingKind::StorageImageWrite,
                    BindingKind::UniformBuffer,
                    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
                ];
                let mut spec = vec![
                    SpecializationConstant {
                        constant_id: 0,
                        value: PASS1_RAW_WG_X,
                    },
                    SpecializationConstant {
                        constant_id: 1,
                        value: PASS1_RAW_WG_Y,
                    },
                ];
                if let Some(layout) = awb_layout {
                    bindings.push(BindingKind::ReadWriteStorageBuffer);
                    spec.push(SpecializationConstant {
                        constant_id: AWB_LAYOUT_CONSTANT_ID,
                        value: layout.specialization_value(),
                    });
                }
                ComputePipeline::new(
                    context,
                    &ComputePipelineDesc {
                        label: match suffix {
                            "raw10" if prefix == "native" => "denoise-fused-raw10-pack",
                            "raw16" if prefix == "native" => "denoise-fused-raw16-pack",
                            "raw10-awb-s" if prefix == "native" => "denoise-fused-raw10-awb-single",
                            "raw10-awb-g" if prefix == "native" => "denoise-fused-raw10-awb-general",
                            "raw16-awb-s" if prefix == "native" => "denoise-fused-raw16-awb-single",
                            "raw16-awb-g" if prefix == "native" => "denoise-fused-raw16-awb-general",
                            "raw10" => "denoise-fused-area-raw10-pack",
                            "raw16" => "denoise-fused-area-raw16-pack",
                            "raw10-awb-s" => "denoise-fused-area-raw10-awb-single",
                            "raw10-awb-g" => "denoise-fused-area-raw10-awb-general",
                            "raw16-awb-s" => "denoise-fused-area-raw16-awb-single",
                            _ => "denoise-fused-area-raw16-awb-general",
                        },
                        spirv,
                        bindings: &bindings,
                        push_constant_bytes: 0,
                        specialization: &spec,
                        frame_slots,
                    },
                )
            };
        Ok(Self {
            raw10: make("raw10", raw10_spirv, BindingKind::ReadOnlyStorageBuffer, None)?,
            raw16: make("raw16", raw16_spirv, BindingKind::SampledImage, None)?,
            raw10_awb_single: make(
                "raw10-awb-s",
                raw10_awb_spirv,
                BindingKind::ReadOnlyStorageBuffer,
                Some(AwbGroupLayout::SingleTilePerGroup),
            )?,
            raw10_awb_general: make(
                "raw10-awb-g",
                raw10_awb_spirv,
                BindingKind::ReadOnlyStorageBuffer,
                Some(AwbGroupLayout::General),
            )?,
            raw16_awb_single: make(
                "raw16-awb-s",
                raw16_awb_spirv,
                BindingKind::SampledImage,
                Some(AwbGroupLayout::SingleTilePerGroup),
            )?,
            raw16_awb_general: make(
                "raw16-awb-g",
                raw16_awb_spirv,
                BindingKind::SampledImage,
                Some(AwbGroupLayout::General),
            )?,
        })
    }

    fn select(&self, source: &MosaicSource, awb: FrontPassAwbMode, layout: AwbGroupLayout) -> &ComputePipeline {
        match (source, awb, layout) {
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Skip, _) => &self.raw10,
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Skip, _) => &self.raw16,
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::SingleTilePerGroup) => {
                &self.raw10_awb_single
            }
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::General) => {
                &self.raw10_awb_general
            }
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::SingleTilePerGroup) => {
                &self.raw16_awb_single
            }
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::General) => {
                &self.raw16_awb_general
            }
        }
    }

    fn select_mut(
        &mut self,
        source: &MosaicSource,
        awb: FrontPassAwbMode,
        layout: AwbGroupLayout,
    ) -> &mut ComputePipeline {
        match (source, awb, layout) {
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Skip, _) => &mut self.raw10,
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Skip, _) => &mut self.raw16,
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::SingleTilePerGroup) => {
                &mut self.raw10_awb_single
            }
            (MosaicSource::PackedRaw10 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::General) => {
                &mut self.raw10_awb_general
            }
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::SingleTilePerGroup) => {
                &mut self.raw16_awb_single
            }
            (MosaicSource::SampledR16 { .. }, FrontPassAwbMode::Compute, AwbGroupLayout::General) => {
                &mut self.raw16_awb_general
            }
        }
    }

    fn release_slot_after_fence(&self, slot: usize) -> Result<(), GpuError> {
        for p in [
            &self.raw10,
            &self.raw16,
            &self.raw10_awb_single,
            &self.raw10_awb_general,
            &self.raw16_awb_single,
            &self.raw16_awb_general,
        ] {
            p.release_slot_after_fence(slot)?;
        }
        Ok(())
    }
}

pub(crate) struct RawHotPackPipelines {
    native: RawHotPackVariantSet,
    area: RawHotPackVariantSet,
}

impl RawHotPackPipelines {
    fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, GpuError> {
        Ok(Self {
            native: RawHotPackVariantSet::new(
                context,
                frame_slots,
                "native",
                blobs::FUSED_RAW_HOT_PACK_RAW10_COMP,
                blobs::FUSED_RAW_HOT_PACK_RAW16_COMP,
                blobs::FUSED_RAW_HOT_PACK_RAW10_AWB_COMP,
                blobs::FUSED_RAW_HOT_PACK_RAW16_AWB_COMP,
            )?,
            area: RawHotPackVariantSet::new(
                context,
                frame_slots,
                "area",
                blobs::FUSED_RAW_AREA_HOT_PACK_RAW10_COMP,
                blobs::FUSED_RAW_AREA_HOT_PACK_RAW16_COMP,
                blobs::FUSED_RAW_AREA_HOT_PACK_RAW10_AWB_COMP,
                blobs::FUSED_RAW_AREA_HOT_PACK_RAW16_AWB_COMP,
            )?,
        })
    }

    pub fn select(
        &self,
        sampling: PreviewSamplingMode,
        source: &MosaicSource,
        awb: FrontPassAwbMode,
        layout: AwbGroupLayout,
    ) -> &ComputePipeline {
        match sampling {
            PreviewSamplingMode::Native1x1 => self.native.select(source, awb, layout),
            PreviewSamplingMode::AreaBox { .. } => self.area.select(source, awb, layout),
        }
    }

    pub fn select_mut(
        &mut self,
        sampling: PreviewSamplingMode,
        source: &MosaicSource,
        awb: FrontPassAwbMode,
        layout: AwbGroupLayout,
    ) -> &mut ComputePipeline {
        match sampling {
            PreviewSamplingMode::Native1x1 => self.native.select_mut(source, awb, layout),
            PreviewSamplingMode::AreaBox { .. } => self.area.select_mut(source, awb, layout),
        }
    }

    fn release_slot_after_fence(&self, slot: usize) -> Result<(), GpuError> {
        self.native.release_slot_after_fence(slot)?;
        self.area.release_slot_after_fence(slot)
    }
}

pub(crate) struct FusedPipelines {
    pub plane_hot_pack: Option<ComputePipeline>,
    pub raw_hot_pack: Option<RawHotPackPipelines>,
    pub hot_detect: ComputePipeline,
    pub hot_apply: ComputePipeline,
    pub anchor_update: [Option<ComputePipeline>; 3],
    pub temporal_out_cell: [Option<ComputePipeline>; 3],
    pub temporal_out_plane: [Option<ComputePipeline>; 3],
    pub spatial_plane: Option<SpatialModeSet>,
    pub spatial_cell: Option<SpatialModeSet>,
    pub pass1_plane_local: LocalSize,
    pub pass1_raw_local: LocalSize,
    pub off_local: LocalSize,
    pub spatial_local: LocalSize,
}

impl FusedPipelines {
    pub(crate) fn new(
        context: &GpuContext,
        frame_slots: usize,
        with_raw: bool,
        profile: FusedPipelineProfile,
    ) -> Result<Self, GpuError> {
        let pass1_plane_local = LocalSize::new(PASS1_PLANE_WG_X, PASS1_PLANE_WG_Y)?;
        pass1_plane_local.validate_for_device(context)?;
        let pass1_raw_local = LocalSize::new(PASS1_RAW_WG_X, PASS1_RAW_WG_Y)?;
        pass1_raw_local.validate_for_device(context)?;
        let off_local = LocalSize::new(TEMPORAL_OUT_WG_X, TEMPORAL_OUT_WG_Y)?;
        off_local.validate_for_device(context)?;
        let spatial_local = LocalSize::new(SPATIAL_WG_SIZE, SPATIAL_WG_SIZE)?;
        spatial_local.validate_for_device(context)?;
        let update_local = LocalSize::new(UPDATE_WG_SIZE, UPDATE_WG_SIZE)?;
        update_local.validate_for_device(context)?;
        LocalSize::new(64, 1)?.validate_for_device(context)?;

        let plane_hot_spec = [
            SpecializationConstant {
                constant_id: 0,
                value: PASS1_PLANE_WG_X,
            },
            SpecializationConstant {
                constant_id: 1,
                value: PASS1_PLANE_WG_Y,
            },
        ];
        let use_fp16 = context.capabilities().shader_16bit.float16_arithmetic;
        let all = profile == FusedPipelineProfile::All;
        let catmull_only = !all;

        let plane_hot_pack = all
            .then(|| {
                ComputePipeline::new(
                    context,
                    &ComputePipelineDesc {
                        label: "denoise-fused-plane-hot",
                        spirv: blobs::FUSED_PLANE_HOT_PACK_COMP,
                        bindings: &PLANE_HOT_PACK_BINDINGS,
                        push_constant_bytes: 0,
                        specialization: &plane_hot_spec,
                        frame_slots,
                    },
                )
            })
            .transpose()?;

        let anchor_update = make_sampler_slots(
            context,
            "denoise-fused-update",
            blobs::FUSED_ANCHOR_UPDATE_COMP,
            &UPDATE_BINDINGS,
            frame_slots,
            UPDATE_WG_SIZE,
            UPDATE_WG_SIZE,
            catmull_only,
        )?;
        let cell_out_bindings = temporal_out_bindings(false);
        let plane_out_bindings = temporal_out_bindings(true);
        let temporal_out_cell = make_sampler_slots(
            context,
            "denoise-fused-temporal-cell",
            blobs::FUSED_OUTPUT_TEMPORAL_ONLY_CELL_COMP,
            &cell_out_bindings,
            frame_slots,
            TEMPORAL_OUT_WG_X,
            TEMPORAL_OUT_WG_Y,
            catmull_only,
        )?;
        let temporal_out_plane = if all {
            make_sampler_slots(
                context,
                "denoise-fused-temporal-plane",
                blobs::FUSED_OUTPUT_TEMPORAL_ONLY_PLANE_COMP,
                &plane_out_bindings,
                frame_slots,
                TEMPORAL_OUT_WG_X,
                TEMPORAL_OUT_WG_Y,
                false,
            )?
        } else {
            [None, None, None]
        };
        let spatial_plane = all
            .then(|| SpatialModeSet::new(context, frame_slots, true, true))
            .transpose()?;
        let hot_detect = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "denoise-fused-hot-detect",
                spirv: if use_fp16 {
                    blobs::FUSED_HOT_DETECT_F16_COMP
                } else {
                    blobs::FUSED_HOT_DETECT_COMP
                },
                bindings: &HOT_DETECT_BINDINGS,
                push_constant_bytes: 0,
                specialization: &plane_hot_spec,
                frame_slots,
            },
        )?;
        let hot_apply = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "denoise-fused-hot-apply",
                spirv: blobs::FUSED_HOT_APPLY_COMP,
                bindings: &HOT_APPLY_BINDINGS,
                push_constant_bytes: 0,
                specialization: &[],
                frame_slots,
            },
        )?;

        let (raw_hot_pack, spatial_cell) = if with_raw {
            (
                Some(RawHotPackPipelines::new(context, frame_slots)?),
                Some(SpatialModeSet::new(context, frame_slots, false, true)?),
            )
        } else {
            (None, None)
        };

        Ok(Self {
            plane_hot_pack,
            raw_hot_pack,
            hot_detect,
            hot_apply,
            anchor_update,
            temporal_out_cell,
            temporal_out_plane,
            spatial_plane,
            spatial_cell,
            pass1_plane_local,
            pass1_raw_local,
            off_local,
            spatial_local,
        })
    }

    pub(crate) fn pass1_plane_groups(&self, cells: (u32, u32)) -> WorkgroupCount {
        WorkgroupCount::covering(cells.0, cells.1, self.pass1_plane_local)
    }

    pub(crate) fn pass1_raw_groups(&self, cells: (u32, u32)) -> WorkgroupCount {
        WorkgroupCount::covering(cells.0, cells.1, self.pass1_raw_local)
    }

    pub(crate) fn temporal_out_groups(&self, cells: (u32, u32)) -> WorkgroupCount {
        WorkgroupCount::covering(cells.0, cells.1, self.off_local)
    }

    pub(crate) fn spatial_groups(&self, cells: (u32, u32)) -> WorkgroupCount {
        WorkgroupCount::covering(cells.0, cells.1, self.spatial_local)
    }

    pub(crate) fn update_groups(&self, cells: (u32, u32)) -> WorkgroupCount {
        WorkgroupCount {
            x: cells.0.div_ceil(UPDATE_SHARED_TILE).max(1),
            y: cells.1.div_ceil(UPDATE_SHARED_TILE).max(1),
            z: 1,
        }
    }

    pub(crate) fn plane_hot_pack(&self) -> Result<&ComputePipeline, QualityError> {
        self.plane_hot_pack.as_ref().ok_or_else(|| QualityError::InvalidConfig {
            what: "плоскостные пайплайны не созданы в профиле ViewfinderRaw".to_owned(),
        })
    }

    pub(crate) fn plane_hot_pack_mut(&mut self) -> Result<&mut ComputePipeline, QualityError> {
        self.plane_hot_pack.as_mut().ok_or_else(|| QualityError::InvalidConfig {
            what: "плоскостные пайплайны не созданы в профиле ViewfinderRaw".to_owned(),
        })
    }

    pub(crate) fn update_pipeline(&self, sampler: HistorySampler) -> Result<&ComputePipeline, QualityError> {
        self.anchor_update[sampler_index(sampler)]
            .as_ref()
            .ok_or_else(|| QualityError::InvalidConfig {
                what: format!("выборка {sampler:?} не входит в профиль пайплайнов слитого шумодава"),
            })
    }

    pub(crate) fn update_pipeline_mut(
        &mut self,
        sampler: HistorySampler,
    ) -> Result<&mut ComputePipeline, QualityError> {
        self.anchor_update[sampler_index(sampler)]
            .as_mut()
            .ok_or_else(|| QualityError::InvalidConfig {
                what: format!("выборка {sampler:?} не входит в профиль пайплайнов слитого шумодава"),
            })
    }

    pub(crate) fn temporal_out_pipeline(
        &self,
        cell_image: bool,
        sampler: HistorySampler,
    ) -> Result<&ComputePipeline, QualityError> {
        let idx = sampler_index(sampler);
        let slot = if cell_image {
            &self.temporal_out_cell[idx]
        } else {
            &self.temporal_out_plane[idx]
        };
        slot.as_ref().ok_or_else(|| QualityError::InvalidConfig {
            what: format!("выходной пайплайн (cell_image={cell_image}, {sampler:?}) не создан в текущем профиле"),
        })
    }

    pub(crate) fn temporal_out_pipeline_mut(
        &mut self,
        cell_image: bool,
        sampler: HistorySampler,
    ) -> Result<&mut ComputePipeline, QualityError> {
        let idx = sampler_index(sampler);
        let slot = if cell_image {
            &mut self.temporal_out_cell[idx]
        } else {
            &mut self.temporal_out_plane[idx]
        };
        slot.as_mut().ok_or_else(|| QualityError::InvalidConfig {
            what: format!("выходной пайплайн (cell_image={cell_image}, {sampler:?}) не создан в текущем профиле"),
        })
    }

    pub(crate) fn release_slot_after_fence(&self, slot: usize) -> Result<(), GpuError> {
        if let Some(p) = &self.plane_hot_pack {
            p.release_slot_after_fence(slot)?;
        }
        if let Some(raw) = &self.raw_hot_pack {
            raw.release_slot_after_fence(slot)?;
        }
        self.hot_detect.release_slot_after_fence(slot)?;
        self.hot_apply.release_slot_after_fence(slot)?;
        for p in self
            .anchor_update
            .iter()
            .chain(self.temporal_out_cell.iter())
            .chain(self.temporal_out_plane.iter())
            .flatten()
        {
            p.release_slot_after_fence(slot)?;
        }
        if let Some(plane) = &self.spatial_plane {
            plane.release_slot_after_fence(slot)?;
        }
        if let Some(cell) = &self.spatial_cell {
            cell.release_slot_after_fence(slot)?;
        }
        Ok(())
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "генерация 1 (CatmullRom) или всех 3 пайплайнов по режимам выборки"
)]
fn make_sampler_slots(
    context: &GpuContext,
    label: &'static str,
    spirv: &'static [u8],
    bindings: &[BindingKind],
    frame_slots: usize,
    local_x: u32,
    local_y: u32,
    catmull_only: bool,
) -> Result<[Option<ComputePipeline>; 3], GpuError> {
    let make = |idx: u32| {
        if catmull_only && idx != 2 {
            Ok(None)
        } else {
            create_sampler_pipeline(context, label, spirv, bindings, frame_slots, local_x, local_y, idx).map(Some)
        }
    };
    Ok([make(0)?, make(1)?, make(2)?])
}

#[expect(
    clippy::too_many_arguments,
    reason = "специализация локального размера группы и режима выборки истории"
)]
pub(super) fn create_sampler_pipeline(
    context: &GpuContext,
    label: &'static str,
    spirv: &'static [u8],
    bindings: &[BindingKind],
    frame_slots: usize,
    local_x: u32,
    local_y: u32,
    sampler_value: u32,
) -> Result<ComputePipeline, GpuError> {
    let spec = [
        SpecializationConstant {
            constant_id: 0,
            value: local_x,
        },
        SpecializationConstant {
            constant_id: 1,
            value: local_y,
        },
        SpecializationConstant {
            constant_id: SAMPLER_CONSTANT_ID,
            value: sampler_value,
        },
    ];
    ComputePipeline::new(
        context,
        &ComputePipelineDesc {
            label,
            spirv,
            bindings,
            push_constant_bytes: 0,
            specialization: &spec,
            frame_slots,
        },
    )
}

pub(super) fn sampler_index(sampler: HistorySampler) -> usize {
    match sampler {
        HistorySampler::Nearest => 0,
        HistorySampler::Bilinear => 1,
        HistorySampler::CatmullRom => 2,
    }
}
