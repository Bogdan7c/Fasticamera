//! Вид «Совмещение» на GPU: три плоскости с CPU и по картинке на каждый показываемый вариант.
//!
//! # Владение
//! [`AlignmentGpu`] владеет тремя буферами плоскостей (текущий кадр, прошлый перенесённый, прошлый как есть), одним
//! пайплайном и картинками вариантов ([`AlignmentDisplay`]). Плоскости готовит CPU (`engine::alignment`), сюда они
//! только загружаются; никакой математики совмещения здесь нет.
//!
//! # Как картинка попадает в показ
//! После [`AlignmentGpu::record`] картинка лежит в раскладке «чтение в compute» (`SampledRead(Compute)`) — ровно то,
//! что требует [`super::compose::ComposeSource::new`], как у [`super::removed_view::RemovedView`]. Размер картинки —
//! полезная область кадра: плоскость читается с коэффициентом 2 (пиксель сетки = квадрат 2×2).
//!
//! # Смена усиления и варианта
//! Плоскости лежат в буферах до следующего нового кадра, поэтому смена усиления, варианта или раскладки — это только
//! повторная запись шейдера и сборки окна: ни CPU, ни загрузка заново не нужны.

use ash::vk;
use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, LocalSize, SpecializationConstant, WorkgroupCount,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::{DeviceBuffer, record_compute_pass_dependency};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};

use super::shader_blobs as blobs;
use crate::engine::alignment::planes::AlignmentPlanes;
use crate::engine::alignment_api::AlignmentDisplay;
use crate::removed_gain::RemovedGain;

/// Размер рабочей группы по каждой оси: шейдер поэлементный.
const WORKGROUP_SIDE: u32 = 16;
/// Размер push-констант (`AlignmentPush`): шесть 32-битных слов.
const PUSH_CONSTANT_BYTES: u32 = 24;
/// Привязки: три плоскости и картинка.
const BINDINGS: [BindingKind; 4] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::StorageImageWrite,
];
/// Байт на отсчёт плоскости (`f32`).
const BYTES_PER_SAMPLE: u64 = 4;
/// Сторона сетки буферов-заглушек серого режима: привязке нужен хоть один отсчёт, читать его шейдер не будет.
const NEUTRAL_PLANE_SIDE: u32 = 1;
/// Вариантов вида (по набору дескрипторов на каждый: в одном командном буфере наборы не переписываются).
const DISPLAY_COUNT: usize = 3;

/// Режимы шейдера (те же числа, что константы `MODE_*` в `alignment_view.comp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShaderMode {
    DifferenceAligned = 0,
    DifferenceUnaligned = 1,
    Overlay = 2,
    /// Нет совмещения: ровно серый.
    Neutral = 3,
}

/// Ошибка вида «Совмещение» на GPU.
#[derive(Debug, thiserror::Error)]
pub enum AlignmentViewError {
    /// Ошибка GPU.
    #[error("вид «Совмещение»: GPU: {0}")]
    Gpu(#[from] GpuError),
    /// Картинка варианта ещё не записана.
    #[error("вид «Совмещение»: картинка варианта ещё не записана")]
    NoPicture,
    /// Плоскости не загружены, а шейдер просят читать их.
    #[error("вид «Совмещение»: плоскости ещё не загружены")]
    NoPlanes,
}

/// Что лежит в буферах плоскостей.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanesContent {
    /// Ничего не загружено или совмещения нет: картинка серая.
    Neutral,
    /// Загружены плоскости результата с этим номером.
    Uploaded { generation: u64 },
}

/// Три буфера плоскостей одной сетки.
struct PlaneBuffers {
    current: DeviceBuffer,
    aligned: DeviceBuffer,
    unaligned: DeviceBuffer,
    width: u32,
    height: u32,
}

/// Картинка одного варианта и её последнее использование.
struct DisplayImage {
    image: StorageImage,
    last_use: StorageImagePreviousUse,
    recorded: bool,
}

/// Вид «Совмещение» на GPU (см. модуль).
pub struct AlignmentGpu {
    pipeline: ComputePipeline,
    local: LocalSize,
    context: GpuContext,
    buffers: Option<PlaneBuffers>,
    content: PlanesContent,
    images: [Option<DisplayImage>; DISPLAY_COUNT],
}

impl AlignmentGpu {
    /// Создаёт пайплайн; буферы и картинки появятся при первой загрузке и записи.
    pub fn new(context: &GpuContext) -> Result<Self, AlignmentViewError> {
        let local = LocalSize::new(WORKGROUP_SIDE, WORKGROUP_SIDE)?;
        local.validate_for_device(context)?;
        let pipeline = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "isp-lab-alignment-view",
                spirv: blobs::ALIGNMENT_VIEW_COMP,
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
                frame_slots: DISPLAY_COUNT,
            },
        )?;
        Ok(Self {
            pipeline,
            local,
            context: context.clone(),
            buffers: None,
            content: PlanesContent::Neutral,
            images: [None, None, None],
        })
    }

    /// Какой результат сейчас лежит в буферах (`None` — ничего или «нет совмещения»).
    pub fn uploaded_generation(&self) -> Option<u64> {
        match self.content {
            PlanesContent::Neutral => None,
            PlanesContent::Uploaded { generation } => Some(generation),
        }
    }

    /// Загружает плоскости результата `generation`. GPU сейчас не читает буферы (кадр дождан).
    pub fn upload(&mut self, generation: u64, planes: &AlignmentPlanes) -> Result<(), AlignmentViewError> {
        self.ensure_buffers(planes.width, planes.height)?;
        let Some(buffers) = self.buffers.as_ref() else {
            return Err(AlignmentViewError::NoPlanes);
        };
        buffers.current.upload_blocking(&samples_to_bytes(&planes.current))?;
        buffers
            .aligned
            .upload_blocking(&samples_to_bytes(&planes.previous_aligned))?;
        buffers
            .unaligned
            .upload_blocking(&samples_to_bytes(&planes.previous_unaligned))?;
        self.content = PlanesContent::Uploaded { generation };
        Ok(())
    }

    /// Размер сетки буферов плоскостей (`None` — буферов нет); для тестов памяти.
    #[cfg(test)]
    pub fn plane_grid(&self) -> Option<(u32, u32)> {
        self.buffers.as_ref().map(|buffers| (buffers.width, buffers.height))
    }

    /// Совмещения нет: картинка будет серой, плоскости не читаются.
    pub fn show_neutral(&mut self) {
        self.content = PlanesContent::Neutral;
    }

    /// Записывает картинку варианта `display` размером `extent` и отдаёт её на чтение в compute.
    pub fn record(
        &mut self,
        display: AlignmentDisplay,
        extent: vk::Extent2D,
        command_buffer: vk::CommandBuffer,
        gain: RemovedGain,
    ) -> Result<(), AlignmentViewError> {
        let mode = self.shader_mode(display);
        // Серому режиму плоскости не нужны, но шейдер привязывает три буфера: без загрузки создаются буферы на один
        // отсчёт (шейдер в сером режиме их не читает), а не на всю сетку кадра.
        if self.buffers.is_none() {
            self.ensure_buffers(NEUTRAL_PLANE_SIDE, NEUTRAL_PLANE_SIDE)?;
        }
        self.ensure_image(display, extent)?;
        let Some(buffers) = self.buffers.as_ref() else {
            return Err(AlignmentViewError::NoPlanes);
        };
        let slot = display_slot(display);
        let Some(entry) = self.images[slot].as_mut() else {
            return Err(AlignmentViewError::NoPicture);
        };
        self.pipeline.bind(
            slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: buffers.current.read_only_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: buffers.aligned.read_only_binding(),
                },
                BindingWrite {
                    binding: 2,
                    resource: buffers.unaligned.read_only_binding(),
                },
                BindingWrite {
                    binding: 3,
                    resource: entry.image.storage_binding(),
                },
            ],
        )?;
        let push: Vec<u8> = [extent.width, extent.height, buffers.width, buffers.height, mode as u32]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .chain(gain.factor().to_ne_bytes())
            .collect();
        let groups = WorkgroupCount::covering(extent.width, extent.height, self.local);
        // Плоскости записаны загрузкой до этого командного буфера; зависимость защищает ещё и от прошлых проходов.
        record_compute_pass_dependency(&self.context, command_buffer);
        entry
            .image
            .record_prepare_for_compute_write(command_buffer, entry.last_use);
        self.pipeline.record_dispatch(command_buffer, slot, &push, groups)?;
        entry
            .image
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Compute);
        entry.last_use = StorageImagePreviousUse::SampledRead(ConsumerStage::Compute);
        entry.recorded = true;
        Ok(())
    }

    /// Fence кадра сигнален: наборы дескрипторов снова можно переписывать.
    pub fn release_after_fence(&self) -> Result<(), AlignmentViewError> {
        for slot in 0..DISPLAY_COUNT {
            self.pipeline.release_slot_after_fence(slot)?;
        }
        Ok(())
    }

    /// Картинка варианта и её последнее использование (для сборки окна).
    pub fn picture(
        &self,
        display: AlignmentDisplay,
    ) -> Result<(&StorageImage, StorageImagePreviousUse), AlignmentViewError> {
        let entry = self.images[display_slot(display)]
            .as_ref()
            .filter(|entry| entry.recorded)
            .ok_or(AlignmentViewError::NoPicture)?;
        Ok((&entry.image, entry.last_use))
    }

    fn shader_mode(&self, display: AlignmentDisplay) -> ShaderMode {
        match (self.content, display) {
            (PlanesContent::Neutral, _) => ShaderMode::Neutral,
            (PlanesContent::Uploaded { .. }, AlignmentDisplay::Aligned) => ShaderMode::DifferenceAligned,
            (PlanesContent::Uploaded { .. }, AlignmentDisplay::Unaligned) => ShaderMode::DifferenceUnaligned,
            (PlanesContent::Uploaded { .. }, AlignmentDisplay::Overlay) => ShaderMode::Overlay,
        }
    }

    /// Буферы под сетку `width × height`: размер сменился (другая серия) — создаются заново.
    fn ensure_buffers(&mut self, width: u32, height: u32) -> Result<(), AlignmentViewError> {
        let fits = self
            .buffers
            .as_ref()
            .is_some_and(|buffers| buffers.width == width && buffers.height == height);
        if fits {
            return Ok(());
        }
        let bytes = u64::from(width) * u64::from(height) * BYTES_PER_SAMPLE;
        self.buffers = Some(PlaneBuffers {
            current: DeviceBuffer::new(&self.context, bytes)?,
            aligned: DeviceBuffer::new(&self.context, bytes)?,
            unaligned: DeviceBuffer::new(&self.context, bytes)?,
            width,
            height,
        });
        self.content = PlanesContent::Neutral;
        Ok(())
    }

    /// Картинка варианта нужного размера.
    fn ensure_image(&mut self, display: AlignmentDisplay, extent: vk::Extent2D) -> Result<(), AlignmentViewError> {
        let slot = display_slot(display);
        let fits = self.images[slot].as_ref().is_some_and(|entry| {
            entry.image.extent().width == extent.width && entry.image.extent().height == extent.height
        });
        if fits {
            return Ok(());
        }
        self.images[slot] = Some(DisplayImage {
            image: StorageImage::new(
                &self.context,
                &StorageImageDesc {
                    extent,
                    format_policy: StorageFormatPolicy::HalfFloatOnly,
                    usage: StorageImageUsage::ComputeWriteSampledRead,
                },
            )?,
            last_use: StorageImagePreviousUse::NotUsedYet,
            recorded: false,
        });
        Ok(())
    }
}

/// Номер набора дескрипторов и картинки варианта.
fn display_slot(display: AlignmentDisplay) -> usize {
    match display {
        AlignmentDisplay::Aligned => 0,
        AlignmentDisplay::Unaligned => 1,
        AlignmentDisplay::Overlay => 2,
    }
}

/// Отсчёты плоскости в байты для загрузки (порядок байт машины, как читает шейдер).
fn samples_to_bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|sample| sample.to_ne_bytes()).collect()
}
