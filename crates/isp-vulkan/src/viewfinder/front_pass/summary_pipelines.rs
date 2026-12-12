//! Набор пайплайнов-близнецов со сводкой уровней для ОДНОГО режима выборки (1:1 или area-box): шесть пайплайнов
//! `RAW10`/`RAW16` × без AWB / AWB `SingleTile` / AWB `General`, ровно как у обычных наборов проходов.
//!
//! Один тип на оба прохода (передний проход `isp-vulkan` и первый проход шумодава `denoise-vulkan`): их наборы
//! отличаются только привязками до AWB, размером группы, SPIR-V и именами, а выбор по `источник × AWB × раскладка AWB`
//! одинаков. Привязка буфера сводки — следующая за всеми прочими привязками варианта (после AWB, если он есть); её
//! номер даёт [`FrontLevelsTwinSet::summary_binding`] — единственное место, где он считается.

use gpu_vulkan::compute::{
    BindingKind, BindingWrite, ComputePipeline, ComputePipelineDesc, DescriptorResource, LocalSize,
    SpecializationConstant,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;

use super::{AWB_LAYOUT_CONSTANT_ID, FrontPassAwbMode};
use crate::viewfinder::awb_group_layout::AwbGroupLayout;
use crate::viewfinder::preview_grid::PreviewSamplingMode;

/// Предкомпилированный SPIR-V четырёх шейдеров-близнецов набора (AWB-варианты общие для `SingleTile` и `General`).
#[derive(Debug, Clone, Copy)]
pub struct FrontLevelsTwinSpirv {
    /// `RAW10` без AWB.
    pub raw10: &'static [u8],
    /// `RAW16` без AWB.
    pub raw16: &'static [u8],
    /// `RAW10` с AWB.
    pub raw10_awb: &'static [u8],
    /// `RAW16` с AWB.
    pub raw16_awb: &'static [u8],
}

/// Имена шести пайплайнов набора (для ошибок и журналов Vulkan).
#[derive(Debug, Clone, Copy)]
pub struct FrontLevelsTwinLabels {
    /// `RAW10` без AWB.
    pub raw10: &'static str,
    /// `RAW16` без AWB.
    pub raw16: &'static str,
    /// `RAW10`, AWB `SingleTile`.
    pub raw10_awb_single: &'static str,
    /// `RAW10`, AWB `General`.
    pub raw10_awb_general: &'static str,
    /// `RAW16`, AWB `SingleTile`.
    pub raw16_awb_single: &'static str,
    /// `RAW16`, AWB `General`.
    pub raw16_awb_general: &'static str,
}

/// Вариант прохода кадра: по нему выбираются пайплайн (обычный или близнец) и номер привязки сводки. Общий для обоих
/// проходов (передний проход и первый проход шумодава).
#[derive(Clone, Copy)]
pub struct FrontLevelsPassVariant<'a> {
    /// Источник кадра (`RAW10`-буфер или `RAW16`-картинка).
    pub source: &'a MosaicSource,
    /// Считает ли проход статистику AWB в этом кадре.
    pub awb: FrontPassAwbMode,
    /// Раскладка групп по плиткам AWB (выбирает пайплайн AWB-варианта).
    pub layout: AwbGroupLayout,
    /// Как проход читает источник.
    pub sampling: PreviewSamplingMode,
}

impl<'a> FrontLevelsPassVariant<'a> {
    /// Собирает вариант прохода кадра.
    pub fn new(
        source: &'a MosaicSource,
        awb: FrontPassAwbMode,
        layout: AwbGroupLayout,
        sampling: PreviewSamplingMode,
    ) -> Self {
        Self {
            source,
            awb,
            layout,
            sampling,
        }
    }
}

/// Описание набора близнецов.
#[derive(Debug, Clone, Copy)]
pub struct FrontLevelsTwinDesc<'a> {
    /// Слотов кадров в полёте.
    pub frame_slots: usize,
    /// Размер рабочей группы (constant_id 0 и 1 шейдера).
    pub local_size: LocalSize,
    /// Привязки ПОСЛЕ источника (привязка 0 — `RAW10`-буфер или `RAW16`-картинка) и ДО AWB, по порядку номеров.
    pub bindings_after_source: &'a [BindingKind],
    /// SPIR-V близнецов.
    pub spirv: FrontLevelsTwinSpirv,
    /// Имена пайплайнов.
    pub labels: FrontLevelsTwinLabels,
}

/// Шесть пайплайнов-близнецов одного режима выборки.
pub struct FrontLevelsTwinSet {
    raw10: ComputePipeline,
    raw16: ComputePipeline,
    raw10_awb_single: ComputePipeline,
    raw10_awb_general: ComputePipeline,
    raw16_awb_single: ComputePipeline,
    raw16_awb_general: ComputePipeline,
    /// Привязок до AWB (источник + `bindings_after_source`): номер привязки AWB, если он есть.
    bindings_before_awb: u32,
}

impl std::fmt::Debug for FrontLevelsTwinSet {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "FrontLevelsTwinSet({} привязок до AWB)",
            self.bindings_before_awb
        )
    }
}

impl FrontLevelsTwinSet {
    /// Строит шесть пайплайнов (число зависит только от набора, не от сетки зон и не от размера кадра).
    pub fn new(context: &GpuContext, desc: &FrontLevelsTwinDesc<'_>) -> Result<Self, GpuError> {
        let make = |label: &'static str,
                    spirv: &'static [u8],
                    source: BindingKind,
                    awb_layout: Option<AwbGroupLayout>|
         -> Result<ComputePipeline, GpuError> {
            let mut bindings = vec![source];
            bindings.extend_from_slice(desc.bindings_after_source);
            let mut specialization = vec![
                SpecializationConstant {
                    constant_id: 0,
                    value: desc.local_size.x.get(),
                },
                SpecializationConstant {
                    constant_id: 1,
                    value: desc.local_size.y.get(),
                },
            ];
            if let Some(layout) = awb_layout {
                bindings.push(BindingKind::ReadWriteStorageBuffer);
                specialization.push(SpecializationConstant {
                    constant_id: AWB_LAYOUT_CONSTANT_ID,
                    value: layout.specialization_value(),
                });
            }
            // Буфер сводки — последняя привязка варианта.
            bindings.push(BindingKind::ReadWriteStorageBuffer);
            ComputePipeline::new(
                context,
                &ComputePipelineDesc {
                    label,
                    spirv,
                    bindings: &bindings,
                    push_constant_bytes: 0,
                    specialization: &specialization,
                    frame_slots: desc.frame_slots,
                },
            )
        };
        let raw10_source = BindingKind::ReadOnlyStorageBuffer;
        let raw16_source = BindingKind::SampledImage;
        let spirv = desc.spirv;
        let labels = desc.labels;
        let bindings_before_awb = 1 + u32::try_from(desc.bindings_after_source.len()).unwrap_or(u32::MAX - 1);
        Ok(Self {
            raw10: make(labels.raw10, spirv.raw10, raw10_source, None)?,
            raw16: make(labels.raw16, spirv.raw16, raw16_source, None)?,
            raw10_awb_single: make(
                labels.raw10_awb_single,
                spirv.raw10_awb,
                raw10_source,
                Some(AwbGroupLayout::SingleTilePerGroup),
            )?,
            raw10_awb_general: make(
                labels.raw10_awb_general,
                spirv.raw10_awb,
                raw10_source,
                Some(AwbGroupLayout::General),
            )?,
            raw16_awb_single: make(
                labels.raw16_awb_single,
                spirv.raw16_awb,
                raw16_source,
                Some(AwbGroupLayout::SingleTilePerGroup),
            )?,
            raw16_awb_general: make(
                labels.raw16_awb_general,
                spirv.raw16_awb,
                raw16_source,
                Some(AwbGroupLayout::General),
            )?,
            bindings_before_awb,
        })
    }

    /// Сколько пайплайнов строит набор (для проверок «+N с запросом»).
    pub const PIPELINE_COUNT: usize = 6;

    /// Номер привязки буфера сводки в варианте: сразу за привязками до AWB и за самим AWB, если он включён.
    pub fn summary_binding(&self, awb: FrontPassAwbMode) -> u32 {
        match awb {
            FrontPassAwbMode::Skip => self.bindings_before_awb,
            FrontPassAwbMode::Compute => self.bindings_before_awb + 1,
        }
    }

    /// Запись буфера сводки в набор дескрипторов варианта (добавляется к записям прохода).
    pub fn summary_write(&self, awb: FrontPassAwbMode, resource: DescriptorResource) -> BindingWrite {
        BindingWrite {
            binding: self.summary_binding(awb),
            resource,
        }
    }

    /// Пайплайн варианта.
    pub fn select(&self, source: &MosaicSource, awb: FrontPassAwbMode, layout: AwbGroupLayout) -> &ComputePipeline {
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

    /// Тот же выбор, изменяемый (привязка наборов дескрипторов).
    pub fn select_mut(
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

    /// Освобождает наборы дескрипторов слота после fence (параллельно обычным пайплайнам).
    pub fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        for pipeline in [
            &self.raw10,
            &self.raw16,
            &self.raw10_awb_single,
            &self.raw10_awb_general,
            &self.raw16_awb_single,
            &self.raw16_awb_general,
        ] {
            pipeline.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }
}
