//! Обратный экспорт очищенной мозаики `cell_output` (`RGBA16F`, `DN 0..1024`) в 16-битные
//! little-endian отсчёты сенсора (`CleanedRaw16Exporter`) для записи Cleaned DNG (сессия 10, DN9).

use ash::vk;
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, DescriptorResource, LocalSize,
    SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::host_readback::{HostReadbackBuffer, SealedHostBytes};
use gpu_vulkan::one_shot_queue::{CompletedWork, SubmittedWork};
use isp_vulkan::plane_meaning::PlaneMeaningBindings;
use isp_vulkan::quality::QualityError;

use crate::shaders::blobs;

const WG_X: u32 = 16;
const WG_Y: u32 = 16;
const PUSH_BYTES: u32 = 16;

const EXPORT_BINDINGS: [BindingKind; 7] = [
    BindingKind::SampledImage,           // 0: cell_in (RGBA16F)
    BindingKind::SampledImage,           // 1: current_flags_in (R8_UINT)
    BindingKind::ReadOnlyStorageBuffer,  // 2: raw_fallback (words u16)
    BindingKind::UniformBuffer,          // 3: PlaneMeaningParameters
    BindingKind::ReadOnlyStorageBuffer,  // 4: LensShadingMap
    BindingKind::ReadWriteStorageBuffer, // 5: raw_out (words u16)
    BindingKind::UniformBuffer,          // 6: FusedFrame
];

/// Подбирает целочисленный множитель шкалы для Cleaned DNG так, чтобы сохранить точность 16 бит в тенях
/// без переполнения `u16` (`white_level * scale <= 65535`).
pub fn cleaned_dng_level_scale(white_level: u32) -> u16 {
    if white_level <= 1023 {
        64
    } else if white_level <= 4095 {
        16
    } else if white_level <= 16_383 {
        4
    } else {
        1
    }
}

/// Записанный в командный буфер, но ещё не подтверждённый fence-ом экспорт Cleaned DNG отсчётов.
///
/// Как и `PendingRawCapture`: если выбросить не запечатав (и не вызвав `discard_unsubmitted`),
/// буфер чтения намеренно теряется, чтобы не освободить память под работающим GPU.
pub struct PendingCleanedRaw16 {
    slot: usize,
    extent: vk::Extent2D,
    buffer: Option<HostReadbackBuffer>,
}

impl std::fmt::Debug for PendingCleanedRaw16 {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingCleanedRaw16")
            .field("slot", &self.slot)
            .field("extent", &self.extent)
            .finish()
    }
}

impl PendingCleanedRaw16 {
    /// Размер полезной области в пикселях.
    pub fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    /// Связывает буфер чтения с отправленной работой `work` (сразу после submit).
    pub fn note_submitted(&mut self, work: &SubmittedWork) {
        if let Some(buffer) = self.buffer.as_mut() {
            buffer.mark_written_by(work);
        }
    }
}

/// Вычислительный экспортёр очищенного `cell_output` обратно в 16-битные сырые отсчёты сенсора.
pub struct CleanedRaw16Exporter {
    pipeline: ComputePipeline,
    local: LocalSize,
    dummy_fallback: DeviceBuffer,
    in_flight_slot: Option<usize>,
    context: GpuContext,
}

impl CleanedRaw16Exporter {
    /// Создаёт пайплайн экспорта и заглушку на 4 байта для запусков без `raw_fallback`.
    pub fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, QualityError> {
        if frame_slots == 0 {
            return Err(QualityError::InvalidConfig {
                what: "CleanedRaw16Exporter: нужен хотя бы один слот кадра".to_owned(),
            });
        }
        let local = LocalSize::new(WG_X, WG_Y)?;
        local.validate_for_device(context)?;
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "denoise-fused-cell-to-raw16",
                spirv: blobs::FUSED_CELL_TO_RAW16_COMP,
                bindings: &EXPORT_BINDINGS,
                push_constant_bytes: PUSH_BYTES,
                specialization: &[
                    SpecializationConstant {
                        constant_id: 0,
                        value: WG_X,
                    },
                    SpecializationConstant {
                        constant_id: 1,
                        value: WG_Y,
                    },
                ],
                frame_slots,
            },
        )?;
        let dummy_fallback = DeviceBuffer::new(context, 4)?;
        dummy_fallback.upload_blocking(&[0_u8; 4])?;
        Ok(Self {
            pipeline,
            local,
            dummy_fallback,
            in_flight_slot: None,
            context: context.clone(),
        })
    }

    /// Размер выходного буфера под `extent`, байт (`u16` на отсчёт).
    pub fn buffer_bytes(extent: vk::Extent2D) -> u64 {
        u64::from(extent.width) * u64::from(extent.height) * 2
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "полный набор дескрипторов и параметров прохода экспорта"
    )]
    pub(crate) fn record_from_resources(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        extent: vk::Extent2D,
        level_scale: u16,
        cell_in: DescriptorResource,
        current_flags_in: DescriptorResource,
        raw_fallback: Option<DescriptorResource>,
        meaning: PlaneMeaningBindings,
        fused_frame: DescriptorResource,
    ) -> Result<PendingCleanedRaw16, QualityError> {
        if self.in_flight_slot.is_some() {
            return Err(QualityError::InvalidInput {
                what: "CleanedRaw16Exporter: прошлый экспорт ещё не подтверждён fence-ом".to_owned(),
            });
        }
        if extent.width < 2 || extent.height < 2 || !extent.width.is_multiple_of(2) || !extent.height.is_multiple_of(2)
        {
            return Err(QualityError::InvalidInput {
                what: format!(
                    "CleanedRaw16Exporter: размер {}x{} должен быть чётным и ≥ 2×2",
                    extent.width, extent.height
                ),
            });
        }
        if level_scale == 0 {
            return Err(QualityError::InvalidInput {
                what: "CleanedRaw16Exporter: level_scale не может быть 0".to_owned(),
            });
        }

        let size_bytes = Self::buffer_bytes(extent);
        let destination = HostReadbackBuffer::new(&self.context, size_bytes)?;
        let (fallback_resource, use_raw_fallback) = match raw_fallback {
            Some(resource) => (resource, 1_u32),
            None => (self.dummy_fallback.read_only_binding(), 0_u32),
        };
        self.pipeline.bind(
            slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: cell_in,
                },
                BindingWrite {
                    binding: 1,
                    resource: current_flags_in,
                },
                BindingWrite {
                    binding: 2,
                    resource: fallback_resource,
                },
                BindingWrite {
                    binding: 3,
                    resource: meaning.parameters(),
                },
                BindingWrite {
                    binding: 4,
                    resource: meaning.lens_shading_map(),
                },
                BindingWrite {
                    binding: 5,
                    resource: destination.read_write_binding(),
                },
                BindingWrite {
                    binding: 6,
                    resource: fused_frame,
                },
            ],
        )?;

        let groups = WorkgroupCount::covering(extent.width / 2, extent.height / 2, self.local);
        let mut push = [0_u8; PUSH_BYTES as usize];
        push[0..4].copy_from_slice(&extent.width.to_ne_bytes());
        push[4..8].copy_from_slice(&extent.height.to_ne_bytes());
        push[8..12].copy_from_slice(&u32::from(level_scale).to_ne_bytes());
        push[12..16].copy_from_slice(&use_raw_fallback.to_ne_bytes());

        self.pipeline.check_dispatch(slot, PUSH_BYTES as usize, groups)?;
        record_compute_pass_dependency(&self.context, command_buffer);
        self.pipeline.record_dispatch(command_buffer, slot, &push, groups)?;
        destination.record_compute_write_to_host_read(command_buffer);
        self.in_flight_slot = Some(slot);

        Ok(PendingCleanedRaw16 {
            slot,
            extent,
            buffer: Some(destination),
        })
    }

    /// Подтверждает завершение fence-а, запечатывает байты и освобождает слот дескрипторов.
    pub fn complete_after_fence(
        &mut self,
        mut pending: PendingCleanedRaw16,
        proof: &CompletedWork,
    ) -> Result<SealedHostBytes, QualityError> {
        let Some(slot) = self.in_flight_slot else {
            return Err(QualityError::InvalidInput {
                what: "CleanedRaw16Exporter::complete_after_fence без активного экспорта".to_owned(),
            });
        };
        if pending.slot != slot {
            return Err(QualityError::InvalidInput {
                what: "CleanedRaw16Exporter::complete_after_fence получил чужой слот".to_owned(),
            });
        }
        let Some(buffer) = pending.buffer.take() else {
            return Err(QualityError::InvalidInput {
                what: "CleanedRaw16Exporter: экспорт уже запечатан".to_owned(),
            });
        };
        self.pipeline.release_slot_after_fence(slot)?;
        self.in_flight_slot = None;
        buffer.seal(proof).map_err(|refusal| {
            let what = refusal.to_string();
            std::mem::forget(refusal.buffer);
            QualityError::Gpu(GpuError::InvalidState { what })
        })
    }

    /// Отменяет не отправленный на GPU экспорт, освобождая слот дескрипторов и буфер без утечки.
    pub fn discard_unsubmitted(&mut self, mut pending: PendingCleanedRaw16) -> Result<(), QualityError> {
        if pending.buffer.take().is_none() {
            return Ok(());
        }
        if let Some(slot) = self.in_flight_slot.take() {
            self.pipeline.release_slot_after_fence(slot)?;
        }
        Ok(())
    }
}
