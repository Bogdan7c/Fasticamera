//! GPU-бэкенд кандидата 2: разномасштабный `LumaChroma` (цветность на четверти разрешения + лёгкая 3×3 яркость).
//!
//! # Ресурсы и барьеры
//! Владеет ровно двумя промежуточными картинками `RGBA16F` в четверти разрешения (`qw × qh`,
//! где `qw = ceil(cw / 2)`, `qh = ceil(ch / 2)`):
//! - `q_ycc`: усреднённые `(Y, Cr, Cb, n_eff)` после прохода `downsample`;
//! - `q_chroma_clean`: очищенная цветность `(Y, Cr_clean, Cb_clean, n_eff)` после прохода `chroma`.
//!
//! После каждого записывающего прохода картинка немедленно переводится в `SHADER_READ_ONLY_OPTIMAL`
//! (`ConsumerStage::Compute`), поэтому между кадрами `prev_use` всегда `NotUsedYet` либо
//! `SampledRead(ConsumerStage::Compute)`, что даёт корректный WAR-барьер на следующей записи.

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, DescriptorResource, LocalSize};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};
use isp_vulkan::plane_meaning::PlaneMeaningBindings;
use isp_vulkan::quality::{MosaicStageFrame, QualityError};

use super::common_uniforms::{create_spatial_pipeline, groups_for_extent, quarter_extent};
use crate::shaders::blobs;

const DOWNSAMPLE_BINDINGS: [BindingKind; 6] = [
    BindingKind::ReadOnlyStorageBuffer, // 0 — plane_in
    BindingKind::SampledImage,          // 1 — count_tex (utexture2D)
    BindingKind::StorageImageWrite,     // 2 — q_ycc_out (rgba16f)
    BindingKind::UniformBuffer,         // 3 — SpatialFrame
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

const CHROMA_BINDINGS: [BindingKind; 5] = [
    BindingKind::SampledImage,      // 0 — q_ycc_tex (texture2D)
    BindingKind::StorageImageWrite, // 1 — q_chroma_clean_out (rgba16f)
    BindingKind::UniformBuffer,     // 2 — SpatialFrame
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

const RECONSTRUCT_BINDINGS: [BindingKind; 7] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — plane_in
    BindingKind::ReadWriteStorageBuffer, // 1 — plane_out
    BindingKind::SampledImage,           // 2 — count_tex (utexture2D)
    BindingKind::SampledImage,           // 3 — q_chroma_clean_tex (texture2D)
    BindingKind::UniformBuffer,          // 4 — SpatialFrame
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

pub(crate) struct LumaChromaBackend {
    cell_extent: vk::Extent2D,
    quarter_extent: vk::Extent2D,
    local: LocalSize,
    q_ycc: StorageImage,
    q_ycc_prev_use: StorageImagePreviousUse,
    q_chroma_clean: StorageImage,
    q_chroma_clean_prev_use: StorageImagePreviousUse,
    downsample: ComputePipeline,
    chroma: ComputePipeline,
    reconstruct: ComputePipeline,
}

impl LumaChromaBackend {
    /// Создать две промежуточные картинки `RGBA16F` четверти разрешения и три compute-пайплайна.
    pub(crate) fn new(context: &GpuContext, plane_extent: vk::Extent2D, frame_slots: usize) -> Result<Self, GpuError> {
        let cell_extent = vk::Extent2D {
            width: plane_extent.width / 2,
            height: plane_extent.height / 2,
        };
        let quarter_extent = quarter_extent(plane_extent);
        let local = LocalSize::new(16, 16)?;
        local.validate_for_device(context)?;

        let quarter_desc = StorageImageDesc {
            extent: quarter_extent,
            format_policy: StorageFormatPolicy::HalfFloatOnly,
            usage: StorageImageUsage::ComputeWriteSampledRead,
        };
        let q_ycc = StorageImage::new(context, &quarter_desc)?;
        let q_chroma_clean = StorageImage::new(context, &quarter_desc)?;

        let downsample = create_spatial_pipeline(
            context,
            "denoise_spatial_lc_downsample",
            blobs::SPATIAL_LC_DOWNSAMPLE_COMP,
            &DOWNSAMPLE_BINDINGS,
            local,
            0,
            frame_slots,
        )?;
        let chroma = create_spatial_pipeline(
            context,
            "denoise_spatial_lc_chroma",
            blobs::SPATIAL_LC_CHROMA_COMP,
            &CHROMA_BINDINGS,
            local,
            0,
            frame_slots,
        )?;
        let reconstruct = create_spatial_pipeline(
            context,
            "denoise_spatial_lc_reconstruct",
            blobs::SPATIAL_LC_RECONSTRUCT_COMP,
            &RECONSTRUCT_BINDINGS,
            local,
            0,
            frame_slots,
        )?;

        Ok(Self {
            cell_extent,
            quarter_extent,
            local,
            q_ycc,
            q_ycc_prev_use: StorageImagePreviousUse::NotUsedYet,
            q_chroma_clean,
            q_chroma_clean_prev_use: StorageImagePreviousUse::NotUsedYet,
            downsample,
            chroma,
            reconstruct,
        })
    }

    /// Суммарный объём двух промежуточных `RGBA16F` картинок четверти разрешения (`2 * qw * qh * 8`).
    pub(crate) fn intermediate_bytes(&self) -> u64 {
        self.q_ycc.size_bytes() + self.q_chroma_clean.size_bytes()
    }

    /// Проверить геометрию dispatch всех трёх проходов до записи команд.
    pub(crate) fn check(&self) -> Result<(), QualityError> {
        let quarter_groups = groups_for_extent(self.quarter_extent, self.local);
        let cell_groups = groups_for_extent(self.cell_extent, self.local);
        self.downsample.check_dispatch_shape(0, quarter_groups)?;
        self.chroma.check_dispatch_shape(0, quarter_groups)?;
        self.reconstruct.check_dispatch_shape(0, cell_groups)?;
        Ok(())
    }

    /// Записать три прохода `LumaChroma` с явными переходами раскладок промежуточных картинок.
    pub(crate) fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        frame_uniform: DescriptorResource,
        count_image: DescriptorResource,
    ) -> Result<(), QualityError> {
        let slot = frame.frame_slot;
        let meaning = frame.meaning.bindings();
        let plane_in = frame.planes.input().read_only_binding();
        let plane_out = frame.planes.output().read_write_binding();

        let downsample_writes = [
            BindingWrite {
                binding: 0,
                resource: plane_in,
            },
            BindingWrite {
                binding: 1,
                resource: count_image,
            },
            BindingWrite {
                binding: 2,
                resource: self.q_ycc.storage_binding(),
            },
            BindingWrite {
                binding: 3,
                resource: frame_uniform,
            },
            BindingWrite {
                binding: 4,
                resource: meaning.parameters(),
            },
            BindingWrite {
                binding: 5,
                resource: meaning.lens_shading_map(),
            },
        ];
        let chroma_writes = [
            BindingWrite {
                binding: 0,
                resource: self.q_ycc.read_only_binding(),
            },
            BindingWrite {
                binding: 1,
                resource: self.q_chroma_clean.storage_binding(),
            },
            BindingWrite {
                binding: 2,
                resource: frame_uniform,
            },
            BindingWrite {
                binding: 3,
                resource: meaning.parameters(),
            },
            BindingWrite {
                binding: 4,
                resource: meaning.lens_shading_map(),
            },
        ];
        let reconstruct_writes = [
            BindingWrite {
                binding: 0,
                resource: plane_in,
            },
            BindingWrite {
                binding: 1,
                resource: plane_out,
            },
            BindingWrite {
                binding: 2,
                resource: count_image,
            },
            BindingWrite {
                binding: 3,
                resource: self.q_chroma_clean.read_only_binding(),
            },
            BindingWrite {
                binding: 4,
                resource: frame_uniform,
            },
            BindingWrite {
                binding: 5,
                resource: meaning.parameters(),
            },
            BindingWrite {
                binding: 6,
                resource: meaning.lens_shading_map(),
            },
        ];

        // Привязываем все три набора до записи барьеров и dispatch-ей.
        self.downsample.bind(slot, &downsample_writes)?;
        self.chroma.bind(slot, &chroma_writes)?;
        self.reconstruct.bind(slot, &reconstruct_writes)?;

        let quarter_groups = groups_for_extent(self.quarter_extent, self.local);
        let cell_groups = groups_for_extent(self.cell_extent, self.local);

        // Проход 1: downsample → q_ycc.
        self.q_ycc
            .record_prepare_for_compute_write(command_buffer, self.q_ycc_prev_use);
        self.downsample
            .record_dispatch(command_buffer, slot, &[], quarter_groups)?;
        self.q_ycc
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.q_ycc_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);

        // Проход 2: chroma → q_chroma_clean.
        self.q_chroma_clean
            .record_prepare_for_compute_write(command_buffer, self.q_chroma_clean_prev_use);
        self.chroma.record_dispatch(command_buffer, slot, &[], quarter_groups)?;
        self.q_chroma_clean
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.q_chroma_clean_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);

        // Проход 3: reconstruct → plane_out.
        self.reconstruct
            .record_dispatch(command_buffer, slot, &[], cell_groups)?;
        Ok(())
    }

    /// Освободить наборы дескрипторов слота после сигнала fence.
    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.downsample.release_slot_after_fence(frame_slot)?;
        self.chroma.release_slot_after_fence(frame_slot)?;
        self.reconstruct.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}
