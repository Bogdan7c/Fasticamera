//! GPU-бэкенд кандидата 1: 3-уровневый стационарный вейвлет (`à trous`) в пространстве ячеек `(Y, Cr, Cb, Dg)`.
//!
//! # Ресурсы и проходы
//! Хранит 4 полуразрешённые (`W/2 × H/2`) картинки `RGBA16F`:
//! * `ycc_a`, `ycc_b` — ping-pong аппроксимации сигнала `(Y, Cr, Cb, Dg)` в DN;
//! * `detail_acc` — накопитель очищенных деталей по всем 3 уровням (`imageLoad`/`imageStore` в `GENERAL`);
//! * `sigma_eff` — эффективные пороги `1σ` по четырём каналам в DN.
//!
//! Проходы на кадр (размер рабочей группы `16×16`):
//! 1. `pack`: `plane_in` + `count_tex` → `ycc_a`, `sigma_eff`.
//! 2. `atrous` (`level = 0, step = 1`): `ycc_a` → `ycc_b`, инициализация `detail_acc` (без отдельной очистки).
//! 3. `atrous` (`level = 1, step = 2`): `ycc_b` → `ycc_a`, обновление `detail_acc`.
//! 4. `atrous` (`level = 2, step = 4`): `ycc_a` → `ycc_b`, обновление `detail_acc`.
//! 5. `final`: `ycc_b` + `detail_acc` + `plane_in` → `plane_out`.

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

use super::common_uniforms::{create_spatial_pipeline, groups_for_extent};
use crate::shaders::blobs;

const PACK_BINDINGS: [BindingKind; 7] = [
    BindingKind::ReadOnlyStorageBuffer, // 0 — plane_in
    BindingKind::StorageImageWrite,     // 1 — ycc_out (rgba16f)
    BindingKind::StorageImageWrite,     // 2 — sigma_eff_out (rgba16f)
    BindingKind::SampledImage,          // 3 — count_tex (utexture2D)
    BindingKind::UniformBuffer,         // 4 — SpatialFrame
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

const ATROUS_BINDINGS: [BindingKind; 5] = [
    BindingKind::SampledImage,      // 0 — ycc_in (texture2D)
    BindingKind::StorageImageWrite, // 1 — ycc_out (rgba16f)
    BindingKind::StorageImageWrite, // 2 — detail_acc (rgba16f read/write в GENERAL)
    BindingKind::SampledImage,      // 3 — sigma_eff_tex (texture2D)
    BindingKind::UniformBuffer,     // 4 — SpatialFrame
];

const FINAL_BINDINGS: [BindingKind; 7] = [
    BindingKind::ReadOnlyStorageBuffer,  // 0 — plane_in
    BindingKind::ReadWriteStorageBuffer, // 1 — plane_out
    BindingKind::SampledImage,           // 2 — ycc_low2_tex (texture2D)
    BindingKind::SampledImage,           // 3 — detail_acc_tex (texture2D)
    BindingKind::UniformBuffer,          // 4 — SpatialFrame
    PlaneMeaningBindings::PARAMETERS_KIND,
    PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
];

const ATROUS_PUSH_BYTES: u32 = 8;

/// GPU-бэкенд кандидата `Wavelet`.
pub(crate) struct WaveletBackend {
    cell_extent: vk::Extent2D,
    local: LocalSize,
    ycc_a: StorageImage,
    ycc_b: StorageImage,
    detail_acc: StorageImage,
    sigma_eff: StorageImage,
    ycc_a_prev_use: StorageImagePreviousUse,
    ycc_b_prev_use: StorageImagePreviousUse,
    detail_prev_use: StorageImagePreviousUse,
    sigma_prev_use: StorageImagePreviousUse,
    pack: ComputePipeline,
    // Две обёртки пайплайна для противоположных направлений ping-pong: `DescriptorRing` запрещает
    // перепривязывать разные ресурсы в один и тот же слот до подтверждения fence.
    atrous_a_to_b: ComputePipeline,
    atrous_b_to_a: ComputePipeline,
    final_pass: ComputePipeline,
}

impl WaveletBackend {
    pub(crate) fn new(context: &GpuContext, plane_extent: vk::Extent2D, frame_slots: usize) -> Result<Self, GpuError> {
        let cell_extent = vk::Extent2D {
            width: plane_extent.width / 2,
            height: plane_extent.height / 2,
        };
        let local = LocalSize::new(16, 16)?;
        local.validate_for_device(context)?;

        let rgba16f_desc = StorageImageDesc {
            extent: cell_extent,
            format_policy: StorageFormatPolicy::HalfFloatOnly,
            usage: StorageImageUsage::ComputeWriteSampledRead,
        };
        let ycc_a = StorageImage::new(context, &rgba16f_desc)?;
        let ycc_b = StorageImage::new(context, &rgba16f_desc)?;
        let detail_acc = StorageImage::new(context, &rgba16f_desc)?;
        let sigma_eff = StorageImage::new(context, &rgba16f_desc)?;

        let pack = create_spatial_pipeline(
            context,
            "denoise_spatial_wavelet_pack",
            blobs::SPATIAL_WAVELET_PACK_COMP,
            &PACK_BINDINGS,
            local,
            0,
            frame_slots,
        )?;
        let atrous_a_to_b = create_spatial_pipeline(
            context,
            "denoise_spatial_wavelet_atrous_a_to_b",
            blobs::SPATIAL_WAVELET_ATROUS_COMP,
            &ATROUS_BINDINGS,
            local,
            ATROUS_PUSH_BYTES,
            frame_slots,
        )?;
        let atrous_b_to_a = create_spatial_pipeline(
            context,
            "denoise_spatial_wavelet_atrous_b_to_a",
            blobs::SPATIAL_WAVELET_ATROUS_COMP,
            &ATROUS_BINDINGS,
            local,
            ATROUS_PUSH_BYTES,
            frame_slots,
        )?;
        let final_pass = create_spatial_pipeline(
            context,
            "denoise_spatial_wavelet_final",
            blobs::SPATIAL_WAVELET_FINAL_COMP,
            &FINAL_BINDINGS,
            local,
            0,
            frame_slots,
        )?;

        Ok(Self {
            cell_extent,
            local,
            ycc_a,
            ycc_b,
            detail_acc,
            sigma_eff,
            ycc_a_prev_use: StorageImagePreviousUse::NotUsedYet,
            ycc_b_prev_use: StorageImagePreviousUse::NotUsedYet,
            detail_prev_use: StorageImagePreviousUse::NotUsedYet,
            sigma_prev_use: StorageImagePreviousUse::NotUsedYet,
            pack,
            atrous_a_to_b,
            atrous_b_to_a,
            final_pass,
        })
    }

    pub(crate) fn intermediate_bytes(&self) -> u64 {
        self.ycc_a.size_bytes() + self.ycc_b.size_bytes() + self.detail_acc.size_bytes() + self.sigma_eff.size_bytes()
    }

    pub(crate) fn check(&self) -> Result<(), QualityError> {
        let groups = groups_for_extent(self.cell_extent, self.local);
        self.pack.check_dispatch_shape(0, groups)?;
        self.atrous_a_to_b
            .check_dispatch_shape(ATROUS_PUSH_BYTES as usize, groups)?;
        self.atrous_b_to_a
            .check_dispatch_shape(ATROUS_PUSH_BYTES as usize, groups)?;
        self.final_pass.check_dispatch_shape(0, groups)?;
        Ok(())
    }

    pub(crate) fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
        frame_uniform: DescriptorResource,
        count_image: DescriptorResource,
    ) -> Result<(), QualityError> {
        let slot = frame.frame_slot;
        let groups = groups_for_extent(self.cell_extent, self.local);
        let meaning = frame.meaning.bindings();

        // Все привязки и проверки форм — ДО первой команды в буфере.
        let pack_writes = [
            write(0, frame.planes.input().read_only_binding()),
            write(1, self.ycc_a.storage_binding()),
            write(2, self.sigma_eff.storage_binding()),
            write(3, count_image),
            write(4, frame_uniform),
            write(5, meaning.parameters()),
            write(6, meaning.lens_shading_map()),
        ];
        let atrous_ab_writes = [
            write(0, self.ycc_a.read_only_binding()),
            write(1, self.ycc_b.storage_binding()),
            write(2, self.detail_acc.storage_binding()),
            write(3, self.sigma_eff.read_only_binding()),
            write(4, frame_uniform),
        ];
        let atrous_ba_writes = [
            write(0, self.ycc_b.read_only_binding()),
            write(1, self.ycc_a.storage_binding()),
            write(2, self.detail_acc.storage_binding()),
            write(3, self.sigma_eff.read_only_binding()),
            write(4, frame_uniform),
        ];
        let final_writes = [
            write(0, frame.planes.input().read_only_binding()),
            write(1, frame.planes.output().read_write_binding()),
            write(2, self.ycc_b.read_only_binding()),
            write(3, self.detail_acc.read_only_binding()),
            write(4, frame_uniform),
            write(5, meaning.parameters()),
            write(6, meaning.lens_shading_map()),
        ];

        self.pack.bind(slot, &pack_writes)?;
        self.atrous_a_to_b.bind(slot, &atrous_ab_writes)?;
        self.atrous_b_to_a.bind(slot, &atrous_ba_writes)?;
        self.final_pass.bind(slot, &final_writes)?;

        self.pack.check_dispatch(slot, 0, groups)?;
        self.atrous_a_to_b
            .check_dispatch(slot, ATROUS_PUSH_BYTES as usize, groups)?;
        self.atrous_b_to_a
            .check_dispatch(slot, ATROUS_PUSH_BYTES as usize, groups)?;
        self.final_pass.check_dispatch(slot, 0, groups)?;

        // Проход 1: упаковка ячейки 2×2 в `ycc_a` и расчёт `sigma_eff`.
        self.ycc_a
            .record_prepare_for_compute_write(command_buffer, self.ycc_a_prev_use);
        self.sigma_eff
            .record_prepare_for_compute_write(command_buffer, self.sigma_prev_use);
        self.pack.record_dispatch(command_buffer, slot, &[], groups)?;
        self.ycc_a
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.sigma_eff
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);

        // Проход 2a: уровень 0 (шаг 1), `ycc_a -> ycc_b`, инициализация `detail_acc`.
        self.ycc_b
            .record_prepare_for_compute_write(command_buffer, self.ycc_b_prev_use);
        self.detail_acc
            .record_prepare_for_compute_write(command_buffer, self.detail_prev_use);
        self.atrous_a_to_b
            .record_dispatch(command_buffer, slot, &atrous_push(0, 1), groups)?;
        self.ycc_b
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);

        // Проход 2b: уровень 1 (шаг 2), `ycc_b -> ycc_a`, накопление в `detail_acc` в раскладке GENERAL.
        self.ycc_a.record_prepare_for_compute_write(
            command_buffer,
            StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
        );
        self.detail_acc
            .record_prepare_for_compute_write(command_buffer, StorageImagePreviousUse::ComputeWrite);
        self.atrous_b_to_a
            .record_dispatch(command_buffer, slot, &atrous_push(1, 2), groups)?;
        self.ycc_a
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);

        // Проход 2c: уровень 2 (шаг 4), `ycc_a -> ycc_b`, завершение накопления `detail_acc`.
        self.ycc_b.record_prepare_for_compute_write(
            command_buffer,
            StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
        );
        self.detail_acc
            .record_prepare_for_compute_write(command_buffer, StorageImagePreviousUse::ComputeWrite);
        self.atrous_a_to_b
            .record_dispatch(command_buffer, slot, &atrous_push(2, 4), groups)?;
        self.ycc_b
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.detail_acc
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);

        // Проход 3: сборка `low2 + detail_acc` в `plane_out` с побитовым сохранением обрезки.
        self.final_pass.record_dispatch(command_buffer, slot, &[], groups)?;

        self.ycc_a_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        self.ycc_b_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        self.detail_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        self.sigma_prev_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        Ok(())
    }

    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.pack.release_slot_after_fence(frame_slot)?;
        self.atrous_a_to_b.release_slot_after_fence(frame_slot)?;
        self.atrous_b_to_a.release_slot_after_fence(frame_slot)?;
        self.final_pass.release_slot_after_fence(frame_slot)?;
        Ok(())
    }
}

fn atrous_push(level: u32, step_size: u32) -> [u8; ATROUS_PUSH_BYTES as usize] {
    let mut bytes = [0u8; ATROUS_PUSH_BYTES as usize];
    bytes[0..4].copy_from_slice(&level.to_le_bytes());
    bytes[4..8].copy_from_slice(&step_size.to_le_bytes());
    bytes
}

fn write(binding: u32, resource: DescriptorResource) -> BindingWrite {
    BindingWrite { binding, resource }
}
