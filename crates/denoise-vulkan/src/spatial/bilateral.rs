//! GPU-бэкенд кандидата 3: один проход joint-bilateral 5×5 в `shared`-памяти без промежуточных картинок.

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, DescriptorResource, LocalSize, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use isp_vulkan::plane_meaning::PlaneMeaningBindings;
use isp_vulkan::quality::{MosaicStageFrame, QualityError};

use super::common_uniforms::{create_spatial_pipeline, groups_for_extent};
use crate::shaders::blobs;

/// Размер рабочей группы: 16×16 ячеек (одна нить = одна ячейка 2×2, тайл `shared` 20×20).
const BILATERAL_LOCAL_X: u32 = 16;
const BILATERAL_LOCAL_Y: u32 = 16;

const BILATERAL_BINDINGS: [BindingKind; 6] = [
    BindingKind::ReadOnlyStorageBuffer,          // 0 — plane_in
    BindingKind::ReadWriteStorageBuffer,         // 1 — plane_out
    BindingKind::SampledImage,                   // 2 — count_tex (`utexture2D`)
    BindingKind::UniformBuffer,                  // 3 — SpatialFrame
    PlaneMeaningBindings::PARAMETERS_KIND,       // 4 — PlaneMeaningParameters
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND, // 5 — LensShadingMap
];

mod binding {
    pub const PLANE_IN: u32 = 0;
    pub const PLANE_OUT: u32 = 1;
    pub const COUNT_TEX: u32 = 2;
    pub const FRAME: u32 = 3;
    pub const MEANING: u32 = 4;
    pub const LENS_SHADING: u32 = 5;
}

/// Однопроходный GPU-исполнитель `SpatialVariant::Bilateral` с нулём промежуточных буферов.
pub(crate) struct BilateralBackend {
    pipeline: ComputePipeline,
    groups: WorkgroupCount,
}

impl BilateralBackend {
    /// Создать пайплайн двустороннего фильтра и рассчитать сетку групп под `plane_extent`.
    pub(crate) fn new(context: &GpuContext, plane_extent: vk::Extent2D, frame_slots: usize) -> Result<Self, GpuError> {
        Self::new_with_shader(
            context,
            "denoise_spatial_bilateral",
            blobs::SPATIAL_BILATERAL_COMP,
            plane_extent,
            frame_slots,
        )
    }

    /// Создать однопроходный 5×5 фильтр в `shared`-памяти с заданным SPIR-V (`Bilateral` или `ChromaOnlyHalfRes`).
    pub(crate) fn new_with_shader(
        context: &GpuContext,
        label: &'static str,
        spirv: &'static [u8],
        plane_extent: vk::Extent2D,
        frame_slots: usize,
    ) -> Result<Self, GpuError> {
        let local = LocalSize::new(BILATERAL_LOCAL_X, BILATERAL_LOCAL_Y)?;
        local.validate_for_device(context)?;
        let pipeline = create_spatial_pipeline(context, label, spirv, &BILATERAL_BINDINGS, local, 0, frame_slots)?;
        let cell_extent = vk::Extent2D {
            width: plane_extent.width / 2,
            height: plane_extent.height / 2,
        };
        let groups = groups_for_extent(cell_extent, local);
        Ok(Self { pipeline, groups })
    }

    /// Промежуточные GPU-картинки не выделяются ни при каких условиях (`0` байт).
    pub(crate) fn intermediate_bytes(&self) -> u64 {
        0
    }

    /// Проверить допустимость геометрии dispatch перед записью команд.
    pub(crate) fn check(&self) -> Result<(), QualityError> {
        self.pipeline.check_dispatch_shape(0, self.groups)?;
        Ok(())
    }

    /// Привязать ресурсы кадра и записать один compute-проход `spatial_bilateral.comp`.
    pub(crate) fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        frame_uniform: DescriptorResource,
        count_image: DescriptorResource,
    ) -> Result<(), QualityError> {
        let slot = frame.frame_slot;
        let meaning = frame.meaning.bindings();
        let writes = [
            BindingWrite {
                binding: binding::PLANE_IN,
                resource: frame.planes.input().read_only_binding(),
            },
            BindingWrite {
                binding: binding::PLANE_OUT,
                resource: frame.planes.output().read_write_binding(),
            },
            BindingWrite {
                binding: binding::COUNT_TEX,
                resource: count_image,
            },
            BindingWrite {
                binding: binding::FRAME,
                resource: frame_uniform,
            },
            BindingWrite {
                binding: binding::MEANING,
                resource: meaning.parameters(),
            },
            BindingWrite {
                binding: binding::LENS_SHADING,
                resource: meaning.lens_shading_map(),
            },
        ];
        self.pipeline.bind(slot, &writes)?;
        self.pipeline.record_dispatch(command_buffer, slot, &[], self.groups)?;
        Ok(())
    }

    /// Освободить слот набора дескрипторов после срабатывания fence кадра.
    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.pipeline.release_slot_after_fence(frame_slot)
    }
}
