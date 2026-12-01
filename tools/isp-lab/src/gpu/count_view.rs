//! Вид «Сложилось кадров»: карта накопления временного слоя набора (`lab_stages::StageCountMap`) в картинку — где
//! память копилась (светлее), где сброшена движением (чёрный — один кадр), где насыщение (красный).
//!
//! # Владение
//! [`CountView`] владеет пайплайном и своей картинкой (fp16). Буфер карты принадлежит стадии стороны набора; вид его
//! только читает и только в том же командном буфере, где сторона записала кадр (пары памяти слоя меняются местами
//! каждый кадр, поэтому привязка берётся заново на каждую запись).
//!
//! # Как картинка попадает в показ
//! После [`CountView::record`] картинка лежит в раскладке «чтение в compute», как у вида «что убрано»: дальше её
//! собирает тот же `compose` (шторка, увеличение, поворот).

use ash::vk;
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};
use lab_stages::{StageCountMap, StageCountStorage};

use super::shader_blobs as blobs;

/// Размер рабочей группы по каждой оси: шейдер поэлементный.
const WORKGROUP_SIDE: u32 = 16;
/// Размер push-констант (`CountPush`): ширина, высота, предел накопления.
const PUSH_CONSTANT_BYTES: u32 = 12;
/// Привязки буферной карты (`FrameFollowing`): storage-буфер, картинка.
const BUFFER_BINDINGS: [BindingKind; 2] = [BindingKind::ReadOnlyStorageBuffer, BindingKind::StorageImageWrite];
/// Привязки однобайтовой карты (`Anchored`): `utexture2D` (`R8_UINT`), картинка.
const BYTE_BINDINGS: [BindingKind; 2] = [BindingKind::SampledImage, BindingKind::StorageImageWrite];
/// Набор дескрипторов (кадр в полёте один).
const FRAME_SLOT: usize = 0;

/// Ошибка вида «Сложилось кадров».
#[derive(Debug, thiserror::Error)]
pub enum CountViewError {
    /// Ошибка GPU.
    #[error("вид «Сложилось кадров»: GPU: {0}")]
    Gpu(#[from] GpuError),
    /// Картинки ещё нет: карта не записывалась.
    #[error("вид «Сложилось кадров»: карта ещё не записана")]
    NoPicture,
    /// У набора нет карты накопления: не включена стадия с памятью кадров (временной слой) или она ещё не писала кадр.
    #[error("вид «Сложилось кадров»: в наборе не включена временная стадия — карты накопления нет")]
    NoCountMap,
}

/// Вид «Сложилось кадров» одного набора (см. модуль).
pub struct CountView {
    buffer_pipeline: ComputePipeline,
    byte_pipeline: ComputePipeline,
    local: LocalSize,
    context: GpuContext,
    image: Option<StorageImage>,
    last_use: StorageImagePreviousUse,
    recorded: bool,
}

impl CountView {
    /// Создаёт оба пайплайна вида (`HalfFloatBuffer` и `ByteImage`); картинка появится при первой записи.
    pub fn new(context: &GpuContext) -> Result<Self, CountViewError> {
        let local = LocalSize::new(WORKGROUP_SIDE, WORKGROUP_SIDE)?;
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
        let buffer_pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "isp-lab-count-view",
                spirv: blobs::COUNT_VIEW_COMP,
                bindings: &BUFFER_BINDINGS,
                push_constant_bytes: PUSH_CONSTANT_BYTES,
                specialization: &specialization,
                frame_slots: 1,
            },
        )?;
        let byte_pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "isp-lab-count-view-byte",
                spirv: blobs::COUNT_VIEW_BYTE_COMP,
                bindings: &BYTE_BINDINGS,
                push_constant_bytes: PUSH_CONSTANT_BYTES,
                specialization: &specialization,
                frame_slots: 1,
            },
        )?;
        Ok(Self {
            buffer_pipeline,
            byte_pipeline,
            local,
            context: context.clone(),
            image: None,
            last_use: StorageImagePreviousUse::NotUsedYet,
            recorded: false,
        })
    }

    /// Записывает картинку карты `map` и отдаёт её на чтение в compute.
    ///
    /// Контракт: карта записана стадией раньше в этом же командном буфере (её запись станет видна чтению после
    /// барьера, который ставит этот вызов); GPU не читает картинку прямо сейчас (кадр дождан).
    pub fn record(&mut self, command_buffer: vk::CommandBuffer, map: &StageCountMap<'_>) -> Result<(), CountViewError> {
        self.ensure_image(map.extent)?;
        let Some(image) = self.image.as_ref() else {
            return Err(CountViewError::NoPicture);
        };
        let push: Vec<u8> = [map.extent.width, map.extent.height]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .chain(map.limit_frames.to_ne_bytes())
            .collect();
        let groups = WorkgroupCount::covering(map.extent.width, map.extent.height, self.local);
        // Карту записал compute-проход стадии: её запись должна стать видна этому чтению.
        record_compute_pass_dependency(&self.context, command_buffer);
        image.record_prepare_for_compute_write(command_buffer, self.last_use);
        match map.storage {
            StageCountStorage::HalfFloatBuffer(counts) => {
                self.buffer_pipeline.bind(
                    FRAME_SLOT,
                    &[
                        BindingWrite {
                            binding: 0,
                            resource: counts.read_only_binding(),
                        },
                        BindingWrite {
                            binding: 1,
                            resource: image.storage_binding(),
                        },
                    ],
                )?;
                self.buffer_pipeline
                    .record_dispatch(command_buffer, FRAME_SLOT, &push, groups)?;
            }
            StageCountStorage::ByteImage { image: counts, .. } => {
                self.byte_pipeline.bind(
                    FRAME_SLOT,
                    &[
                        BindingWrite {
                            binding: 0,
                            resource: counts.sampled_binding(),
                        },
                        BindingWrite {
                            binding: 1,
                            resource: image.storage_binding(),
                        },
                    ],
                )?;
                self.byte_pipeline
                    .record_dispatch(command_buffer, FRAME_SLOT, &push, groups)?;
            }
        }
        image.record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.last_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        self.recorded = true;
        Ok(())
    }

    /// Fence кадра сигнален: наборы дескрипторов снова можно переписывать.
    pub fn release_after_fence(&self) -> Result<(), CountViewError> {
        self.buffer_pipeline.release_slot_after_fence(FRAME_SLOT)?;
        self.byte_pipeline.release_slot_after_fence(FRAME_SLOT)?;
        Ok(())
    }

    /// Картинка последней записи и её последнее использование (для сборки окна).
    pub fn picture(&self) -> Result<(&StorageImage, StorageImagePreviousUse), CountViewError> {
        if !self.recorded {
            return Err(CountViewError::NoPicture);
        }
        let image = self.image.as_ref().ok_or(CountViewError::NoPicture)?;
        Ok((image, self.last_use))
    }

    /// Картинка нужного размера: размер сменился (серия другого размера) — создаётся заново.
    fn ensure_image(&mut self, extent: vk::Extent2D) -> Result<(), CountViewError> {
        let fits = self
            .image
            .as_ref()
            .is_some_and(|image| image.extent().width == extent.width && image.extent().height == extent.height);
        if fits {
            return Ok(());
        }
        self.image = Some(StorageImage::new(
            &self.context,
            &StorageImageDesc {
                extent,
                format_policy: StorageFormatPolicy::HalfFloatOnly,
                usage: StorageImageUsage::ComputeWriteSampledRead,
            },
        )?);
        self.last_use = StorageImagePreviousUse::NotUsedYet;
        self.recorded = false;
        Ok(())
    }
}
