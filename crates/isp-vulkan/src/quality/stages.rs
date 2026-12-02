//! Проходы на краях конвейера: «уровни и баланс» (кадр камеры → мозаика) и «выход» (линейный RGB →
//! цвет → охват → тон → OETF → цель приёмника кадра). Их привязки меняются каждый кадр (источник,
//! uniform слота, цель), поэтому пишутся при записи кадра, а не при создании.

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, DescriptorResource, LocalSize, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::frame_sink::FrameSinkTarget;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::storage_image::StorageImageFormat;

use super::error::QualityError;
use super::frame_params::CfaCode;
use super::pass::{PassPushConstants, QualityPass};
use super::planes::LinearRgbPlanes;
use super::tuning::{HeadroomTuning, LevelsVariant, StabilizerMock};
use crate::frame_style::FrameStyleBindings;
use crate::shaders::blobs;

/// `constant_id` маски отключённых стадий вывода (`v4_output_main.glsl`; 0 и 1 заняты размером группы).
const STAGE_SKIP_MASK_ID: u32 = 2;
/// `constant_id` зафиксированной модели основы тона (`v4_output_main.glsl`).
const FIXED_TONE_MODEL_ID: u32 = 3;
/// `constant_id` макета стабилизатора (`v4_output_main.glsl`; 0 — выключен).
const STABILIZER_MOCK_ID: u32 = 4;

/// Проход 0 для обоих видов кадра (RAW16 — картинка, RAW10 — упакованный буфер).
pub(crate) struct LevelsStage {
    raw16: QualityPass,
    raw10: QualityPass,
    variant: LevelsVariant,
}

impl LevelsStage {
    pub(crate) fn new(
        context: &GpuContext,
        local: LocalSize,
        frame_slots: usize,
        variant: LevelsVariant,
    ) -> Result<Self, GpuError> {
        let bindings = |source: BindingKind| {
            [
                source,
                BindingKind::UniformBuffer,
                BindingKind::ReadWriteStorageBuffer,
                BindingKind::ReadOnlyStorageBuffer,
            ]
        };
        let (label16, spirv16, label10, spirv10): (&str, &[u8], &str, &[u8]) = match variant {
            LevelsVariant::PerSample => (
                "isp-quality-levels-raw16",
                blobs::QUALITY_LEVELS_RAW16_COMP,
                "isp-quality-levels-raw10",
                blobs::QUALITY_LEVELS_RAW10_COMP,
            ),
            LevelsVariant::Cell2x2 => (
                "isp-quality-levels-cell-raw16",
                blobs::FRONT_LEVELS_CELL_RAW16_COMP,
                "isp-quality-levels-cell-raw10",
                blobs::FRONT_LEVELS_CELL_RAW10_COMP,
            ),
        };
        Ok(Self {
            raw16: QualityPass::new(
                context,
                label16,
                spirv16,
                &bindings(BindingKind::SampledImage),
                local,
                frame_slots,
            )?,
            raw10: QualityPass::new(
                context,
                label10,
                spirv10,
                &bindings(BindingKind::ReadOnlyStorageBuffer),
                local,
                frame_slots,
            )?,
            variant,
        })
    }

    /// Fence слота сигнален: наборы слота обоих вариантов снова можно переписывать.
    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.raw16.release_slot_after_fence(frame_slot)?;
        self.raw10.release_slot_after_fence(frame_slot)
    }

    /// Привязывает кадр, uniform слота, карту виньетирования слота и плоскость выхода и проверяет dispatch — БЕЗ записи
    /// команд (звать до первой команды кадра). Возвращает подготовленный проход для [`Self::record`].
    ///
    /// `levels_output` — плоскость, куда уровни пишут мозаику кадра: обычно мозаика демозаика, а при стадии «чтение
    /// соседей» — свободная плоскость (решает цепочка V4, `mosaic_stage::StageRoute`).
    pub(crate) fn bind_and_check(
        &mut self,
        frame_slot: usize,
        source: &MosaicSource,
        frame_parameters: DescriptorResource,
        lens_shading_map: DescriptorResource,
        levels_output: &DeviceBuffer,
        push: &PassPushConstants,
    ) -> Result<(), GpuError> {
        let dispatch_extent = self.dispatch_extent(push.extent);
        let pass = self.pass_for(source);
        pass.bind(
            frame_slot,
            &[
                BindingWrite {
                    binding: 0,
                    resource: source.compute_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: frame_parameters,
                },
                BindingWrite {
                    binding: 2,
                    resource: levels_output.read_write_binding(),
                },
                BindingWrite {
                    binding: 3,
                    resource: lens_shading_map,
                },
            ],
        )?;
        pass.check_with_dispatch_extent(frame_slot, dispatch_extent)
    }

    /// Пишет dispatch прохода, подготовленного [`Self::bind_and_check`] для того же кадра.
    pub(crate) fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        source: &MosaicSource,
        push: &PassPushConstants,
    ) -> Result<(), GpuError> {
        let dispatch_extent = self.dispatch_extent(push.extent);
        self.pass_for(source)
            .record_with_dispatch_extent(command_buffer, frame_slot, dispatch_extent, push)
    }

    fn dispatch_extent(&self, full: vk::Extent2D) -> vk::Extent2D {
        match self.variant {
            LevelsVariant::PerSample => full,
            LevelsVariant::Cell2x2 => vk::Extent2D {
                width: full.width / 2,
                height: full.height / 2,
            },
        }
    }

    fn pass_for(&mut self, source: &MosaicSource) -> &mut QualityPass {
        match source {
            MosaicSource::SampledR16 { .. } => &mut self.raw16,
            MosaicSource::PackedRaw10 { .. } => &mut self.raw10,
        }
    }
}

/// Выходной проход: вариант на каждый формат цели (квалификатор формата в шейдере).
pub(crate) struct OutputStage {
    ten_bit: QualityPass,
    half_float: QualityPass,
    /// Опыты стенда, с которыми собран 10-битный проход: по ним [`Self::check`] отвергает цель fp16.
    tuning: HeadroomTuning,
}

/// Привязки выходного прохода (номера — зеркало `quality_output_main.glsl`): R, G, B (чтение), uniform кадра,
/// цель, блок основы тона (`ToneBaseParameters`, привязка 5), карта виньетирования (привязка 6, белый точки AgX),
/// блок цвета вида (`LookParameters`, привязка 7) и таблица вида (привязка 8).
/// Общие для стенда видео и проявления снимка: оба берут шейдер из `quality_output_main.glsl`.
pub(crate) const OUTPUT_BINDINGS: [BindingKind; 9] = [
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::StorageImageWrite,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
    BindingKind::UniformBuffer,
    BindingKind::ReadOnlyStorageBuffer,
];

/// Ресурсы слота кадра, которые читает выходной проход, кроме плоскостей и цели.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutputUniforms {
    /// Uniform кадра (`FrameParameters`).
    pub frame_parameters: DescriptorResource,
    /// Ресурсы стиля: основа тона, цвет вида, таблица вида (готовит `FrameStyleBuffers`).
    pub style: FrameStyleBindings,
    /// Карта виньетирования слота (по ней считается белый точки).
    pub lens_shading_map: DescriptorResource,
}

/// Привязки выходного прохода по номерам [`OUTPUT_BINDINGS`]: одна запись списка на всех (стенд и снимок).
pub(crate) fn output_binding_writes(
    input: LinearRgbPlanes<'_>,
    uniforms: OutputUniforms,
    target: DescriptorResource,
) -> Vec<BindingWrite> {
    let resources = [
        input.red.read_only_binding(),
        input.green.read_only_binding(),
        input.blue.read_only_binding(),
        uniforms.frame_parameters,
        target,
        uniforms.style.tone_base,
        uniforms.lens_shading_map,
        uniforms.style.look,
        uniforms.style.look_lut,
    ];
    (0_u32..)
        .zip(resources)
        .map(|(binding, resource)| BindingWrite { binding, resource })
        .collect()
}

impl OutputStage {
    /// Создаёт выходной проход. Опыты стенда V4 (отключённые стадии, модель основы, зафиксированная в пайплайне) меняют
    /// только 10-битный вывод; без опытов берётся прежний продуктовый шейдер, поэтому картинка не затронута.
    pub(crate) fn new(
        context: &GpuContext,
        local: LocalSize,
        frame_slots: usize,
        tuning: HeadroomTuning,
    ) -> Result<Self, GpuError> {
        let ten_bit = if tuning.is_output_experiment() {
            QualityPass::new_with_extra_specialization(
                context,
                "isp-quality-output-rgb10a2-v4-skips",
                blobs::V4_OUTPUT_RGB10A2_COMP,
                &OUTPUT_BINDINGS,
                local,
                frame_slots,
                &[
                    SpecializationConstant {
                        constant_id: STAGE_SKIP_MASK_ID,
                        value: tuning.output_skips.mask(),
                    },
                    SpecializationConstant {
                        constant_id: FIXED_TONE_MODEL_ID,
                        value: tuning.output_tone_model.specialization_value(),
                    },
                    SpecializationConstant {
                        constant_id: STABILIZER_MOCK_ID,
                        value: u32::from(tuning.stabilizer_mock == StabilizerMock::MergedWithOutput),
                    },
                ],
            )?
        } else {
            QualityPass::new(
                context,
                "isp-quality-output-rgb10a2",
                blobs::QUALITY_OUTPUT_RGB10A2_COMP,
                &OUTPUT_BINDINGS,
                local,
                frame_slots,
            )?
        };
        Ok(Self {
            ten_bit,
            tuning,
            half_float: QualityPass::new(
                context,
                "isp-quality-output-rgba16f",
                blobs::QUALITY_OUTPUT_RGBA16F_COMP,
                &OUTPUT_BINDINGS,
                local,
                frame_slots,
            )?,
        })
    }

    /// Fence слота сигнален: наборы слота обоих вариантов снова можно переписывать.
    pub(crate) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.ten_bit.release_slot_after_fence(frame_slot)?;
        self.half_float.release_slot_after_fence(frame_slot)
    }

    /// Проверяет dispatch выхода для формата цели `format` без записи команд. Цель ещё не выдана, поэтому
    /// набор не проверяется (он полностью переписывается в [`Self::record`]).
    ///
    /// Опыт вывода встроен только в 10-битный проход. Цель fp16 при опыте — `InvalidInput` (находка аудита I3-06):
    /// иначе кадр молча записался бы продуктовым шейдером и замер показал бы «стадия стоит 0». Сюда доходит и
    /// молчаливый откат `PreferTenBitUnorm` → fp16 на устройстве без 10-битного storage (явный fp16 в конфиге
    /// отвергает ещё `VideoHeadroomConfig::validate`).
    pub(crate) fn check(&self, format: StorageImageFormat, extent: vk::Extent2D) -> Result<(), QualityError> {
        let pass = match format {
            StorageImageFormat::A2B10G10R10Unorm => &self.ten_bit,
            StorageImageFormat::Rgba16Float if self.tuning.is_output_experiment() => {
                return Err(QualityError::InvalidInput {
                    what: format!(
                        "цель приёмника fp16, а опыт вывода {:?} встроен только в 10-битный проход \
                         (устройство без 10-битного storage или приёмник не по конфигу стенда)",
                        self.tuning
                    ),
                });
            }
            StorageImageFormat::Rgba16Float => &self.half_float,
        };
        Ok(pass.check_shape(&output_push(extent))?)
    }

    /// Привязывает вход, uniform и цель, пишет dispatch по размеру плоскостей.
    pub(crate) fn record(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        input: LinearRgbPlanes<'_>,
        uniforms: OutputUniforms,
        target: &FrameSinkTarget,
        extent: vk::Extent2D,
    ) -> Result<(), GpuError> {
        let pass = match target.description.format {
            StorageImageFormat::A2B10G10R10Unorm => &mut self.ten_bit,
            StorageImageFormat::Rgba16Float => &mut self.half_float,
        };
        let writes = output_binding_writes(input, uniforms, target.storage);
        pass.bind(frame_slot, &writes)?;
        pass.record(command_buffer, frame_slot, &output_push(extent))
    }
}

/// Push-константы выхода: выходу CFA не нужна (вход уже RGB), код любой — RGGB.
fn output_push(extent: vk::Extent2D) -> PassPushConstants {
    PassPushConstants::geometry(extent, CfaCode::from_pattern(isp_model::cfa::BayerPattern::RGGB))
}
