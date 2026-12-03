//! GPU-исполнитель пространственного слоя шумодава (`SpatialDenoiser`: `MosaicStage`).
//!
//! Реализует три кандидата ([`SpatialVariant`]): `Wavelet`, `LumaChroma`, `Bilateral`.
//! Выделяет промежуточные GPU-картинки и пайплайны ТОЛЬКО выбранного при создании варианта.

pub mod bilateral;
pub mod common_uniforms;
pub mod count_adapter;
pub mod luma_chroma;
pub mod wavelet;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use denoise_model::NoiseThresholds;
use denoise_model::spatial::{SpatialBypassReason, SpatialCountKind, SpatialOutcome, SpatialParams, SpatialVariant};
use gpu_vulkan::byte_image::ByteStorageImage;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, DescriptorResource, LocalSize, WorkgroupCount};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_vulkan::quality::{MosaicStage, MosaicStageAccess, MosaicStageFrame, MosaicStagePlanes, QualityError};

use self::bilateral::BilateralBackend;
use self::common_uniforms::{
    SPATIAL_COUNT_BYTE_IMAGE, SPATIAL_COUNT_SINGLE, SPATIAL_FRAME_UNIFORM_BYTES, create_spatial_pipeline,
    groups_for_extent, spatial_frame_uniform_bytes,
};
use self::count_adapter::LegacyCountAdapter;
use self::luma_chroma::LumaChromaBackend;
use self::wavelet::WaveletBackend;
use crate::layout::ExtentError;
use crate::shaders::blobs;

const COPY_BINDINGS: [BindingKind; 2] = [BindingKind::ReadOnlyStorageBuffer, BindingKind::ReadWriteStorageBuffer];
const INIT_UNIT_COUNT_BINDINGS: [BindingKind; 1] = [BindingKind::StorageImageWrite];

/// Настройка создания [`SpatialDenoiser`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialDenoiserConfig {
    pub extent: vk::Extent2D,
    pub frame_slots: usize,
    pub variant: SpatialVariant,
    pub params: SpatialParams,
    /// Разрешить конвертацию карты прежней формы `FrameFollowing` (`f16` в `DeviceBuffer`).
    /// На стенде и в продукте для `Anchored` / одиночного кадра — `false` (0 лишних байт памяти).
    pub allow_legacy_half_float_counts: bool,
}

/// Ошибка создания [`SpatialDenoiser`].
#[derive(Debug, thiserror::Error)]
pub enum SpatialCreateError {
    #[error(transparent)]
    Extent(#[from] ExtentError),
    #[error("пространственному слою нужен хотя бы один слот кадра")]
    NoFrameSlots,
    #[error("GPU: {0}")]
    Gpu(#[from] gpu_vulkan::error::GpuError),
}

/// Источник карты накопления, подаваемый перед кадром в [`SpatialDenoiser::prepare_frame`].
#[derive(Debug, Clone, Copy)]
pub enum SpatialCountBinding<'a> {
    /// Временной слой в цепочке ожидается, но карты не отдал — различимый пропуск.
    Missing,
    /// Работа без временного слоя (`N = 1` везде).
    SingleFrame,
    /// Полуразрешённая `R8_UINT` карта накопления `Anchored` (`W/2 × H/2`).
    CellByteImage(&'a ByteStorageImage),
    /// Полноразрешённая `f16` карта прежней формы `FrameFollowing` (`W × H`).
    LegacyHalfFloatBuffer(&'a DeviceBuffer),
}

/// Отчёт о памяти GPU пространственного слоя (в байтах).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpatialMemoryBytes {
    pub intermediate_images: u64,
    pub count_adapter_image: u64,
    pub frame_uniforms: u64,
}

impl SpatialMemoryBytes {
    pub const fn total(self) -> u64 {
        self.intermediate_images + self.count_adapter_image + self.frame_uniforms
    }
}

/// Причина отказа пространственного слоя до записи команд.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpatialRefusal {
    #[error("пространственный слой: факты кадра не поданы")]
    FactsMissing,
    #[error("пространственный слой: факты кадра {prepared}, а записывается кадр {frame}")]
    FactsForAnotherFrame { prepared: u64, frame: u64 },
    #[error("пространственный слой: размер плоскости {actual:?} не совпадает с {expected:?}")]
    ExtentMismatch { expected: (u32, u32), actual: (u32, u32) },
    #[error("пространственный слой: ожидается режим ReadNeighbours")]
    WrongPlaneLayout,
    #[error("пространственный слой: входная и выходная плоскости должны различаться")]
    NeighbourPlanesShared,
    #[error("пространственный слой: буфер плоскости {actual_bytes} байт, нужно {needed_bytes}")]
    PlaneTooSmall { needed_bytes: u64, actual_bytes: u64 },
    #[error("пространственный слой: слот {slot} вне 0..{slots}")]
    FrameSlotOutOfRange { slot: usize, slots: usize },
    #[error("пространственный слой: размер карты накопления {actual:?}, ожидается {expected:?}")]
    CountImageExtentMismatch { expected: (u32, u32), actual: (u32, u32) },
    #[error("пространственный слой: буфер карты FrameFollowing ({actual_bytes} байт) меньше {needed_bytes}")]
    LegacyCountBufferTooSmall { needed_bytes: u64, actual_bytes: u64 },
    #[error("пространственный слой создан без адаптера прежней карты FrameFollowing")]
    LegacyCountAdapterDisabled,
}

/// Итог последнего кадра на GPU.
#[derive(Debug, Clone, PartialEq)]
pub enum SpatialGpuOutcome {
    NoFrameYet,
    Processed(SpatialOutcome),
    Refused(SpatialRefusal),
    Failed,
}

#[derive(Debug, Clone, Copy)]
enum PreparedCountSource {
    Missing,
    SingleFrame,
    CellByteImage {
        resource: DescriptorResource,
        extent: vk::Extent2D,
    },
    LegacyHalfFloatBuffer {
        resource: DescriptorResource,
        size_bytes: u64,
    },
}

#[derive(Debug, Clone)]
struct PreparedSpatialFrame {
    sequence: u64,
    noise: NoiseThresholds,
    counts: PreparedCountSource,
}

enum SpatialBackend {
    Wavelet(Box<WaveletBackend>),
    LumaChroma(Box<LumaChromaBackend>),
    Bilateral(Box<BilateralBackend>),
}

/// Пространственный слой шумодава на GPU.
pub struct SpatialDenoiser {
    extent: vk::Extent2D,
    cell_extent: vk::Extent2D,
    variant: SpatialVariant,
    params: SpatialParams,
    backend: SpatialBackend,
    copy_pipeline: ComputePipeline,
    copy_local: LocalSize,
    init_unit_pipeline: ComputePipeline,
    unit_count: ByteStorageImage,
    unit_count_initialized: bool,
    count_adapter: Option<LegacyCountAdapter>,
    frame_uniforms: Vec<HostBuffer>,
    pending: Option<PreparedSpatialFrame>,
    outcome: SpatialGpuOutcome,
    last_rollback: Option<(SpatialGpuOutcome, bool)>,
}

impl SpatialDenoiser {
    pub fn new(context: &GpuContext, config: SpatialDenoiserConfig) -> Result<Self, SpatialCreateError> {
        let whole_cells = |side: u32| side >= 2 && side.is_multiple_of(2);
        if !(whole_cells(config.extent.width) && whole_cells(config.extent.height)) {
            return Err(ExtentError::NotWholeCells {
                width: config.extent.width,
                height: config.extent.height,
            }
            .into());
        }
        if config.frame_slots == 0 {
            return Err(SpatialCreateError::NoFrameSlots);
        }

        let cell_extent = vk::Extent2D {
            width: config.extent.width / 2,
            height: config.extent.height / 2,
        };
        let backend = match config.variant {
            SpatialVariant::Wavelet => SpatialBackend::Wavelet(Box::new(WaveletBackend::new(
                context,
                config.extent,
                config.frame_slots,
            )?)),
            SpatialVariant::LumaChroma => SpatialBackend::LumaChroma(Box::new(LumaChromaBackend::new(
                context,
                config.extent,
                config.frame_slots,
            )?)),
            SpatialVariant::Bilateral => SpatialBackend::Bilateral(Box::new(BilateralBackend::new(
                context,
                config.extent,
                config.frame_slots,
            )?)),
            SpatialVariant::ChromaOnlyHalfRes => {
                SpatialBackend::Bilateral(Box::new(BilateralBackend::new_with_shader(
                    context,
                    "denoise_spatial_chroma_half",
                    blobs::SPATIAL_CHROMA_HALF_COMP,
                    config.extent,
                    config.frame_slots,
                )?))
            }
        };

        let copy_local = LocalSize::new(32, 2)?;
        copy_local.validate_for_device(context)?;
        let copy_pipeline = create_spatial_pipeline(
            context,
            "denoise_spatial_copy",
            blobs::SPATIAL_COPY_COMP,
            &COPY_BINDINGS,
            copy_local,
            8,
            config.frame_slots,
        )?;
        let init_local = LocalSize::new(1, 1)?;
        let init_unit_pipeline = create_spatial_pipeline(
            context,
            "denoise_spatial_init_unit_count",
            blobs::SPATIAL_INIT_UNIT_COUNT_COMP,
            &INIT_UNIT_COUNT_BINDINGS,
            init_local,
            0,
            config.frame_slots,
        )?;
        let unit_count = ByteStorageImage::new(context, vk::Extent2D { width: 1, height: 1 })?;

        let count_adapter = if config.allow_legacy_half_float_counts {
            Some(LegacyCountAdapter::new(context, cell_extent, config.frame_slots)?)
        } else {
            None
        };

        let frame_uniforms = (0..config.frame_slots)
            .map(|_| HostBuffer::new(context, SPATIAL_FRAME_UNIFORM_BYTES, HostBufferUsage::UniformParameters))
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Self {
            extent: config.extent,
            cell_extent,
            variant: config.variant,
            params: config.params,
            backend,
            copy_pipeline,
            copy_local,
            init_unit_pipeline,
            unit_count,
            unit_count_initialized: false,
            count_adapter,
            frame_uniforms,
            pending: None,
            outcome: SpatialGpuOutcome::NoFrameYet,
            last_rollback: None,
        })
    }

    pub const fn variant(&self) -> SpatialVariant {
        self.variant
    }

    pub fn params(&self) -> &SpatialParams {
        &self.params
    }

    pub fn set_params(&mut self, params: SpatialParams) {
        self.params = params;
    }

    pub fn last_outcome(&self) -> &SpatialGpuOutcome {
        &self.outcome
    }

    /// Откатить итог и инициализацию единичной карты последнего записанного кадра (если буфер не отправили на GPU).
    pub fn note_frame_not_submitted(&mut self) {
        self.pending = None;
        if let Some((prev_outcome, prev_init)) = self.last_rollback.take() {
            self.outcome = prev_outcome;
            self.unit_count_initialized = prev_init;
        }
    }

    pub fn memory_bytes(&self) -> SpatialMemoryBytes {
        let intermediate_images = match &self.backend {
            SpatialBackend::Wavelet(w) => w.intermediate_bytes(),
            SpatialBackend::LumaChroma(lc) => lc.intermediate_bytes(),
            SpatialBackend::Bilateral(b) => b.intermediate_bytes(),
        };
        let count_adapter_image = self.count_adapter.as_ref().map_or(0, LegacyCountAdapter::memory_bytes);
        let frame_uniforms = self.frame_uniforms.iter().map(HostBuffer::size_bytes).sum();
        SpatialMemoryBytes {
            intermediate_images,
            count_adapter_image,
            frame_uniforms,
        }
    }

    pub fn prepare_frame(&mut self, sequence: FrameSequence, noise: NoiseThresholds, counts: SpatialCountBinding<'_>) {
        let prepared_counts = match counts {
            SpatialCountBinding::Missing => PreparedCountSource::Missing,
            SpatialCountBinding::SingleFrame => PreparedCountSource::SingleFrame,
            SpatialCountBinding::CellByteImage(image) => PreparedCountSource::CellByteImage {
                resource: image.sampled_binding(),
                extent: image.extent(),
            },
            SpatialCountBinding::LegacyHalfFloatBuffer(buffer) => PreparedCountSource::LegacyHalfFloatBuffer {
                resource: buffer.read_only_binding(),
                size_bytes: buffer.size_bytes(),
            },
        };
        self.pending = Some(PreparedSpatialFrame {
            sequence: sequence.0,
            noise,
            counts: prepared_counts,
        });
    }

    pub fn refusal_for(&self, frame: &MosaicStageFrame<'_>) -> Result<(), SpatialRefusal> {
        let Some(prepared) = &self.pending else {
            return Err(SpatialRefusal::FactsMissing);
        };
        if prepared.sequence != frame.sequence {
            return Err(SpatialRefusal::FactsForAnotherFrame {
                prepared: prepared.sequence,
                frame: frame.sequence,
            });
        }
        if frame.planes.access() != self.access() {
            return Err(SpatialRefusal::WrongPlaneLayout);
        }
        if let MosaicStagePlanes::ReadNeighbours(planes) = frame.planes
            && planes.check_distinct().is_err()
        {
            return Err(SpatialRefusal::NeighbourPlanesShared);
        }
        if frame.extent != self.extent {
            return Err(SpatialRefusal::ExtentMismatch {
                expected: (self.extent.width, self.extent.height),
                actual: (frame.extent.width, frame.extent.height),
            });
        }
        let needed_bytes = u64::from(self.extent.width) * u64::from(self.extent.height) * 4;
        for plane in [frame.planes.input(), frame.planes.output()] {
            if plane.size_bytes() < needed_bytes {
                return Err(SpatialRefusal::PlaneTooSmall {
                    needed_bytes,
                    actual_bytes: plane.size_bytes(),
                });
            }
        }
        if frame.frame_slot >= self.frame_uniforms.len() {
            return Err(SpatialRefusal::FrameSlotOutOfRange {
                slot: frame.frame_slot,
                slots: self.frame_uniforms.len(),
            });
        }
        match prepared.counts {
            PreparedCountSource::Missing | PreparedCountSource::SingleFrame => {}
            PreparedCountSource::CellByteImage { extent, .. } => {
                if extent != self.cell_extent {
                    return Err(SpatialRefusal::CountImageExtentMismatch {
                        expected: (self.cell_extent.width, self.cell_extent.height),
                        actual: (extent.width, extent.height),
                    });
                }
            }
            PreparedCountSource::LegacyHalfFloatBuffer { size_bytes, .. } => {
                if self.count_adapter.is_none() {
                    return Err(SpatialRefusal::LegacyCountAdapterDisabled);
                }
                let needed = u64::from(self.extent.width) * u64::from(self.extent.height) * 2;
                if size_bytes < needed {
                    return Err(SpatialRefusal::LegacyCountBufferTooSmall {
                        needed_bytes: needed,
                        actual_bytes: size_bytes,
                    });
                }
            }
        }
        Ok(())
    }

    fn ensure_unit_count_initialized(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
    ) -> Result<(), QualityError> {
        if self.unit_count_initialized {
            return Ok(());
        }
        self.unit_count
            .record_prepare_for_compute_write(command_buffer, StorageImagePreviousUse::NotUsedYet);
        let writes = [BindingWrite {
            binding: 0,
            resource: self.unit_count.storage_binding(),
        }];
        self.init_unit_pipeline.bind(slot, &writes)?;
        self.init_unit_pipeline
            .record_dispatch(command_buffer, slot, &[], WorkgroupCount { x: 1, y: 1, z: 1 })?;
        self.unit_count
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.unit_count_initialized = true;
        Ok(())
    }

    fn record_bypass_copy(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame: &MosaicStageFrame<'_>,
    ) -> Result<(), QualityError> {
        let slot = frame.frame_slot;
        let groups = groups_for_extent(self.cell_extent, self.copy_local);
        let writes = [
            BindingWrite {
                binding: 0,
                resource: frame.planes.input().read_only_binding(),
            },
            BindingWrite {
                binding: 1,
                resource: frame.planes.output().read_write_binding(),
            },
        ];
        let mut push = [0u8; 8];
        push[0..4].copy_from_slice(&self.extent.width.to_le_bytes());
        push[4..8].copy_from_slice(&self.extent.height.to_le_bytes());
        self.copy_pipeline.bind(slot, &writes)?;
        self.copy_pipeline
            .record_dispatch(command_buffer, slot, &push, groups)?;
        Ok(())
    }
}

impl MosaicStage for SpatialDenoiser {
    fn access(&self) -> MosaicStageAccess {
        MosaicStageAccess::ReadNeighbours
    }

    fn check(&self, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        self.refusal_for(frame).map_err(|refusal| QualityError::InvalidInput {
            what: refusal.to_string(),
        })?;
        self.copy_pipeline
            .check_dispatch_shape(8, groups_for_extent(self.cell_extent, self.copy_local))?;
        self.init_unit_pipeline
            .check_dispatch_shape(0, WorkgroupCount { x: 1, y: 1, z: 1 })?;
        if let Some(adapter) = &self.count_adapter {
            adapter.check(self.cell_extent)?;
        }
        match &self.backend {
            SpatialBackend::Wavelet(w) => w.check()?,
            SpatialBackend::LumaChroma(lc) => lc.check()?,
            SpatialBackend::Bilateral(b) => b.check()?,
        }
        Ok(())
    }

    fn record(&mut self, command_buffer: vk::CommandBuffer, frame: &MosaicStageFrame<'_>) -> Result<(), QualityError> {
        if let Err(refusal) = self.refusal_for(frame) {
            self.pending = None;
            self.outcome = SpatialGpuOutcome::Refused(refusal.clone());
            return Err(QualityError::InvalidInput {
                what: refusal.to_string(),
            });
        }
        let Some(prepared) = self.pending.take() else {
            self.outcome = SpatialGpuOutcome::Refused(SpatialRefusal::FactsMissing);
            return Err(QualityError::InvalidInput {
                what: SpatialRefusal::FactsMissing.to_string(),
            });
        };
        let prev_outcome = self.outcome.clone();
        let prev_init = self.unit_count_initialized;

        let bypass_reason = match prepared.noise {
            NoiseThresholds::Unavailable(reason) => Some(SpatialBypassReason::NoNoiseModel(reason)),
            NoiseThresholds::Ready(_) => match prepared.counts {
                PreparedCountSource::Missing => Some(SpatialBypassReason::NoCountMap),
                _ if self.params.is_zero_strength() => Some(SpatialBypassReason::ZeroStrength),
                _ => None,
            },
        };
        if let Some(reason) = bypass_reason {
            if let Err(error) = self.record_bypass_copy(command_buffer, frame) {
                self.last_rollback = None;
                self.outcome = SpatialGpuOutcome::Failed;
                return Err(error);
            }
            self.outcome = SpatialGpuOutcome::Processed(SpatialOutcome::Bypassed(reason));
            self.last_rollback = Some((prev_outcome, prev_init));
            return Ok(());
        }

        let slot = frame.frame_slot;
        let (count_mode, count_source, count_resource) = match prepared.counts {
            PreparedCountSource::SingleFrame => {
                if let Err(error) = self.ensure_unit_count_initialized(command_buffer, slot) {
                    self.outcome = SpatialGpuOutcome::Failed;
                    return Err(error);
                }
                (
                    SPATIAL_COUNT_SINGLE,
                    SpatialCountKind::SingleFrame,
                    self.unit_count.sampled_binding(),
                )
            }
            PreparedCountSource::CellByteImage { resource, .. } => {
                (SPATIAL_COUNT_BYTE_IMAGE, SpatialCountKind::AccumulationMap, resource)
            }
            PreparedCountSource::LegacyHalfFloatBuffer { resource, .. } => {
                let adapter = self.count_adapter.as_mut().ok_or_else(|| QualityError::InvalidInput {
                    what: SpatialRefusal::LegacyCountAdapterDisabled.to_string(),
                })?;
                match adapter.convert(command_buffer, slot, resource, self.extent) {
                    Ok(converted) => (SPATIAL_COUNT_BYTE_IMAGE, SpatialCountKind::AccumulationMap, converted),
                    Err(error) => {
                        self.outcome = SpatialGpuOutcome::Failed;
                        return Err(error);
                    }
                }
            }
            PreparedCountSource::Missing => unreachable!("Missing обработан выше как bypass"),
        };

        let uniform_bytes = spatial_frame_uniform_bytes(self.extent, count_mode, false, &self.params, &prepared.noise);
        if let Err(error) = self.frame_uniforms[slot].write_bytes(0, &uniform_bytes) {
            self.outcome = SpatialGpuOutcome::Failed;
            return Err(error.into());
        }
        let frame_uniform = self.frame_uniforms[slot].binding();

        let record_result = match &mut self.backend {
            SpatialBackend::Wavelet(w) => w.record(command_buffer, frame, frame_uniform, count_resource),
            SpatialBackend::LumaChroma(lc) => lc.record(command_buffer, frame, frame_uniform, count_resource),
            SpatialBackend::Bilateral(b) => b.record(command_buffer, frame, frame_uniform, count_resource),
        };
        match record_result {
            Ok(()) => {
                self.outcome = SpatialGpuOutcome::Processed(SpatialOutcome::Applied { count_source });
                self.last_rollback = Some((prev_outcome, prev_init));
                Ok(())
            }
            Err(error) => {
                self.last_rollback = None;
                self.outcome = SpatialGpuOutcome::Failed;
                Err(error)
            }
        }
    }

    fn release_slot_after_fence(&mut self, frame_slot: usize) -> Result<(), QualityError> {
        self.copy_pipeline.release_slot_after_fence(frame_slot)?;
        self.init_unit_pipeline.release_slot_after_fence(frame_slot)?;
        if let Some(adapter) = &self.count_adapter {
            adapter.release_slot_after_fence(frame_slot)?;
        }
        match &self.backend {
            SpatialBackend::Wavelet(w) => w.release_slot_after_fence(frame_slot)?,
            SpatialBackend::LumaChroma(lc) => lc.release_slot_after_fence(frame_slot)?,
            SpatialBackend::Bilateral(b) => b.release_slot_after_fence(frame_slot)?,
        }
        Ok(())
    }
}
