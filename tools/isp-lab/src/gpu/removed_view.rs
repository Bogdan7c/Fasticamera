//! Вид «что убрано»: картинка, где каждый отсчёт мозаики = 0,5 + (до − после) · усиление.
//!
//! # Владение
//! [`RemovedView`] владеет пайплайном разности и своей картинкой (fp16: серый 0,5 в 10-битном UNORM не
//! представим точно, а «ровно серый = ничего не убрано» — главное свойство вида). Срезы «до» и «после» принадлежат
//! [`super::mosaic_tap::MosaicTap`] стороны; вид их только читает.
//!
//! # Как картинка попадает в показ
//! После [`RemovedView::record`] картинка лежит в раскладке «чтение в compute» (`SampledRead(Compute)`) — ровно то,
//! что требует [`super::compose::ComposeSource::new`]. Дальше её собирает тот же `compose`, что и обычные стороны
//! (шторка, увеличение, поворот).
//!
//! # Смена усиления
//! Срезы лежат в буферах до следующего кадра со срезом, поэтому смена усиления — это только повторная запись
//! разности и сборки, без пересчёта кадра и стадий.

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

use super::mosaic_tap::TapPlanes;
use super::shader_blobs as blobs;
use crate::removed_gain::RemovedGain;

/// Размер рабочей группы по каждой оси: шейдер поэлементный.
const WORKGROUP_SIDE: u32 = 16;
/// Размер push-констант (`RemovedPush`): ширина, высота, усиление.
const PUSH_CONSTANT_BYTES: u32 = 12;
/// Привязки: «до», «после», картинка.
const BINDINGS: [BindingKind; 3] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::StorageImageWrite,
];
/// Набор дескрипторов (кадр в полёте один).
const FRAME_SLOT: usize = 0;

/// Ошибка вида «что убрано».
#[derive(Debug, thiserror::Error)]
pub enum RemovedViewError {
    /// Ошибка GPU.
    #[error("вид «что убрано»: GPU: {0}")]
    Gpu(#[from] GpuError),
    /// Картинки ещё нет: разность не записывалась.
    #[error("вид «что убрано»: разность ещё не записана")]
    NoPicture,
}

/// Вид «что убрано» одного набора (см. модуль).
pub struct RemovedView {
    pipeline: ComputePipeline,
    local: LocalSize,
    context: GpuContext,
    image: Option<StorageImage>,
    last_use: StorageImagePreviousUse,
    recorded: bool,
}

impl RemovedView {
    /// Создаёт пайплайн разности; картинка появится при первой записи.
    pub fn new(context: &GpuContext) -> Result<Self, RemovedViewError> {
        let local = LocalSize::new(WORKGROUP_SIDE, WORKGROUP_SIDE)?;
        local.validate_for_device(context)?;
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "isp-lab-removed-view",
                spirv: blobs::REMOVED_VIEW_COMP,
                bindings: &BINDINGS,
                push_constant_bytes: PUSH_CONSTANT_BYTES,
                specialization: &[
                    SpecializationConstant {
                        constant_id: 0,
                        value: local.x.get(),
                    },
                    SpecializationConstant {
                        constant_id: 1,
                        value: local.y.get(),
                    },
                ],
                frame_slots: 1,
            },
        )?;
        Ok(Self {
            pipeline,
            local,
            context: context.clone(),
            image: None,
            last_use: StorageImagePreviousUse::NotUsedYet,
            recorded: false,
        })
    }

    /// Записывает разность срезов `planes` в картинку и отдаёт её на чтение в compute.
    ///
    /// Контракт: срезы записаны ранее (в этом же командном буфере или в уже завершённом), GPU не читает картинку
    /// прямо сейчас (кадр дождан).
    pub fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        planes: &TapPlanes<'_>,
        gain: RemovedGain,
    ) -> Result<(), RemovedViewError> {
        self.ensure_image(planes.extent)?;
        let Some(image) = self.image.as_ref() else {
            return Err(RemovedViewError::NoPicture);
        };
        self.pipeline.bind(
            FRAME_SLOT,
            &[
                BindingWrite {
                    binding: 0,
                    resource: planes.before.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: planes.after.read_only_binding(),
                },
                BindingWrite {
                    binding: 2,
                    resource: image.storage_binding(),
                },
            ],
        )?;
        let push: Vec<u8> = [planes.extent.width, planes.extent.height]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .chain(gain.factor().to_ne_bytes())
            .collect();
        let groups = WorkgroupCount::covering(planes.extent.width, planes.extent.height, self.local);
        // Срезы записаны compute-проходами: их записи должны стать видны этому чтению.
        record_compute_pass_dependency(&self.context, command_buffer);
        image.record_prepare_for_compute_write(command_buffer, self.last_use);
        self.pipeline
            .record_dispatch(command_buffer, FRAME_SLOT, &push, groups)?;
        image.record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        self.last_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        self.recorded = true;
        Ok(())
    }

    /// Fence кадра сигнален: набор дескрипторов снова можно переписывать.
    pub fn release_after_fence(&self) -> Result<(), RemovedViewError> {
        self.pipeline.release_slot_after_fence(FRAME_SLOT)?;
        Ok(())
    }

    /// Картинка последней записи и её последнее использование (для сборки окна).
    pub fn picture(&self) -> Result<(&StorageImage, StorageImagePreviousUse), RemovedViewError> {
        if !self.recorded {
            return Err(RemovedViewError::NoPicture);
        }
        let image = self.image.as_ref().ok_or(RemovedViewError::NoPicture)?;
        Ok((image, self.last_use))
    }

    /// Картинка нужного размера: размер сменился (открыта серия другого размера) — создаётся заново.
    fn ensure_image(&mut self, extent: vk::Extent2D) -> Result<(), RemovedViewError> {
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
