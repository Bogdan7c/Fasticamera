//! Близнецы со сводкой: пайплайны и буферы, строятся лениво по запросу ([`FusedDenoiser::ensure_denoise_summaries`]).
//!
//! # Что строится
//! Близнецы СТРОЯТСЯ ЗЕРКАЛЬНО обычным пайплайнам шумодава, а не «на всякий случай»:
//! * `denoise_hot` — один пайплайн (вариант `f16` или `f32` — как выбрал обычный пайплайн по возможностям устройства);
//! * `denoise_temporal` и `denoise_readout` — по пайплайну на каждую выборку истории, которая есть у обычного набора
//!   (продуктовый профиль `ViewfinderRaw` — только Catmull–Rom, профиль `All` — все три);
//! * `denoise_spatial` — четыре режима (5×5 и 3×3, двусторонний и цветовой), если у шумодава есть ячейковый выход.
//!
//! Итого у продуктового профиля 1 + 1 + 1 + 4 = 7 пайплайнов. [`FusedDenoiser::new`] близнецов не строит: число
//! пайплайнов без слоя сводки не меняется. Сборка на Adreno 740 стоит десятки миллисекунд, поэтому её делают при ВЗВОДЕ
//! камеры, а не посреди кадров.
//!
//! # Пересоздание
//! Близнецы живут в шумодаве. Пересозданный шумодав (смена размера, снятие видеопамяти) — новый, без близнецов:
//! владелец проверяет [`FusedDenoiser::has_denoise_summaries`] и просит построить заново.

use denoise_model::{FusedSpatialMode, HistorySampler};
use gpu_vulkan::compute::{BindingKind, ComputePipeline, ComputePipelineDesc, SpecializationConstant};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use isp_vulkan::quality::QualityError;

use super::error::DenoiseSummaryError;
use super::fields::DenoiseSummaryStage;
use super::stage_buffers::StageSummary;
use crate::fused::FusedDenoiser;
use crate::fused::pipelines::{
    HOT_DETECT_BINDINGS, PASS1_PLANE_WG_X, PASS1_PLANE_WG_Y, SPATIAL_WG_SIZE, TEMPORAL_OUT_WG_X, TEMPORAL_OUT_WG_Y,
    UPDATE_BINDINGS, UPDATE_WG_SIZE, create_sampler_pipeline, sampler_index, spatial_bindings, temporal_out_bindings,
};
use crate::shaders::blobs;

/// Привязка буфера сводки — ПОСЛЕДНЯЯ в наборе привязок близнеца: все привязки обычного пайплайна плюс этот буфер.
fn with_summary_binding(plain: &[BindingKind]) -> Vec<BindingKind> {
    let mut bindings = plain.to_vec();
    bindings.push(BindingKind::ReadWriteStorageBuffer);
    bindings
}

/// Четыре пространственных близнеца (режим выбирает кадр).
pub(super) struct SpatialTwins {
    bilateral_5x5: ComputePipeline,
    chroma_half_5x5: ComputePipeline,
    bilateral_3x3: ComputePipeline,
    chroma_half_3x3: ComputePipeline,
}

impl SpatialTwins {
    fn new(context: &GpuContext, frame_slots: usize) -> Result<Self, GpuError> {
        let bindings = with_summary_binding(&spatial_bindings(false));
        let spec = [
            SpecializationConstant {
                constant_id: 0,
                value: SPATIAL_WG_SIZE,
            },
            SpecializationConstant {
                constant_id: 1,
                value: SPATIAL_WG_SIZE,
            },
        ];
        let make = |label: &'static str, spirv: &'static [u8]| {
            ComputePipeline::new(
                context,
                &ComputePipelineDesc {
                    label,
                    spirv,
                    bindings: &bindings,
                    push_constant_bytes: 0,
                    specialization: &spec,
                    frame_slots,
                },
            )
        };
        Ok(Self {
            bilateral_5x5: make(
                "denoise-fused-spatial-bil-cell-summary",
                blobs::FUSED_SPATIAL_BILATERAL_CELL_SUMMARY_COMP,
            )?,
            chroma_half_5x5: make(
                "denoise-fused-spatial-chroma-cell-summary",
                blobs::FUSED_SPATIAL_CHROMA_HALF_CELL_SUMMARY_COMP,
            )?,
            bilateral_3x3: make(
                "denoise-fused-spatial-bil3-cell-summary",
                blobs::FUSED_SPATIAL_BILATERAL3X3_CELL_SUMMARY_COMP,
            )?,
            chroma_half_3x3: make(
                "denoise-fused-spatial-chroma3-cell-summary",
                blobs::FUSED_SPATIAL_CHROMA_HALF3X3_CELL_SUMMARY_COMP,
            )?,
        })
    }

    /// Пайплайн режима и его имя варианта; `Off` близнеца не имеет (проход не запускается).
    pub(super) fn select_mut(&mut self, mode: FusedSpatialMode) -> Option<(&mut ComputePipeline, &'static str)> {
        match mode {
            FusedSpatialMode::Off => None,
            FusedSpatialMode::Bilateral5x5 => Some((&mut self.bilateral_5x5, "bilateral_5x5")),
            FusedSpatialMode::ChromaOnlyHalfRes => Some((&mut self.chroma_half_5x5, "chroma_half_5x5")),
            FusedSpatialMode::Bilateral3x3 => Some((&mut self.bilateral_3x3, "bilateral_3x3")),
            FusedSpatialMode::ChromaOnlyHalfRes3x3 => Some((&mut self.chroma_half_3x3, "chroma_half_3x3")),
        }
    }

    fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        for pipeline in [
            &self.bilateral_5x5,
            &self.chroma_half_5x5,
            &self.bilateral_3x3,
            &self.chroma_half_3x3,
        ] {
            pipeline.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }
}

/// Пайплайны-близнецы всех стадий.
pub(super) struct TwinPipelines {
    pub(super) hot: ComputePipeline,
    /// Имя варианта `denoise_hot`: `f16` или `f32`.
    pub(super) hot_variant: &'static str,
    /// По выборке истории (`sampler_index`); `None` — обычного пайплайна этой выборки в профиле нет.
    pub(super) temporal: [Option<ComputePipeline>; 3],
    pub(super) readout: [Option<ComputePipeline>; 3],
    pub(super) spatial: SpatialTwins,
}

/// Буферы сводки четырёх стадий.
pub(super) struct StageSummaries {
    pub(super) hot: StageSummary,
    pub(super) temporal: StageSummary,
    pub(super) readout: StageSummary,
    pub(super) spatial: StageSummary,
}

impl StageSummaries {
    /// Сводка стадии по её значению (общие операции над всеми стадиями).
    pub(super) fn stage_mut(&mut self, stage: DenoiseSummaryStage) -> &mut StageSummary {
        match stage {
            DenoiseSummaryStage::Hot => &mut self.hot,
            DenoiseSummaryStage::Temporal => &mut self.temporal,
            DenoiseSummaryStage::Readout => &mut self.readout,
            DenoiseSummaryStage::Spatial => &mut self.spatial,
        }
    }

    pub(super) fn stage(&self, stage: DenoiseSummaryStage) -> &StageSummary {
        match stage {
            DenoiseSummaryStage::Hot => &self.hot,
            DenoiseSummaryStage::Temporal => &self.temporal,
            DenoiseSummaryStage::Readout => &self.readout,
            DenoiseSummaryStage::Spatial => &self.spatial,
        }
    }
}

/// Близнецы + буферы. Пайплайны и буферы — РАЗНЫЕ поля: запись стадии одновременно держит `&mut` на пайплайн и на буфер.
pub(super) struct DenoiseSummaryTwins {
    pub(super) pipelines: TwinPipelines,
    pub(super) summaries: StageSummaries,
}

impl DenoiseSummaryTwins {
    /// После fence слота: освобождает наборы дескрипторов близнецов (параллельно обычным).
    pub(super) fn release_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        self.pipelines.hot.release_slot_after_fence(frame_slot)?;
        for pipeline in self.pipelines.temporal.iter().chain(&self.pipelines.readout).flatten() {
            pipeline.release_slot_after_fence(frame_slot)?;
        }
        self.pipelines.spatial.release_slot_after_fence(frame_slot)
    }

    /// Построены ли близнецы стадий, которые понадобятся с выборкой истории `sampler`.
    pub(super) fn covers_sampler(&self, sampler: HistorySampler) -> bool {
        let index = sampler_index(sampler);
        self.pipelines.temporal[index].is_some() && self.pipelines.readout[index].is_some()
    }
}

/// Имя варианта выборки истории в журнале.
pub(super) const fn sampler_variant_name(sampler: HistorySampler) -> &'static str {
    match sampler {
        HistorySampler::Nearest => "nearest",
        HistorySampler::Bilinear => "bilinear",
        HistorySampler::CatmullRom => "catmull_rom",
    }
}

impl FusedDenoiser {
    /// Строит близнецы со сводками стадий шумодава и буферы сводки (идемпотентно). Вызывать при ВЗВОДЕ камеры, а не
    /// посреди кадров: сборка пайплайнов на Adreno 740 стоит десятки миллисекунд. Число близнецов не зависит от сетки
    /// зон; без этого вызова шумодав не имеет ни одного лишнего пайплайна.
    ///
    /// Шумодав без прямого RAW-пути с ячейковым выходом ([`FusedRawConfig`](crate::FusedRawConfig) не задан) —
    /// [`QualityError::InvalidConfig`] (близнецы строятся только у него).
    pub fn ensure_denoise_summaries(&mut self) -> Result<(), QualityError> {
        if self.denoise_summary.twins.is_some() {
            return Ok(());
        }
        if self.raw.is_none() || self.pipelines.spatial_cell.is_none() {
            return Err(DenoiseSummaryError::UnsupportedConfig {
                reason: "нужен прямой RAW-путь с ячейковым выходом (raw_support)",
            }
            .into());
        }
        let frame_slots = self.fused_uniforms.len();
        let twins = self.build_denoise_summary_twins(frame_slots)?;
        self.denoise_summary.twins = Some(twins);
        Ok(())
    }

    /// Построены ли близнецы со сводками и годятся ли они для ТЕКУЩЕЙ выборки истории шумодава (её меняют
    /// `set_temporal_params` и `apply_preset_params` на лету).
    pub fn has_denoise_summaries(&self) -> bool {
        self.denoise_summary
            .twins
            .as_ref()
            .is_some_and(|twins| twins.covers_sampler(self.temporal_params.sampler))
    }

    fn build_denoise_summary_twins(&self, frame_slots: usize) -> Result<DenoiseSummaryTwins, DenoiseSummaryError> {
        let context = &self.context;
        let use_fp16 = context.capabilities().shader_16bit.float16_arithmetic;
        let hot_spec = [
            SpecializationConstant {
                constant_id: 0,
                value: PASS1_PLANE_WG_X,
            },
            SpecializationConstant {
                constant_id: 1,
                value: PASS1_PLANE_WG_Y,
            },
        ];
        let hot_bindings = with_summary_binding(&HOT_DETECT_BINDINGS);
        let hot = ComputePipeline::new(
            context,
            &ComputePipelineDesc {
                label: "denoise-fused-hot-detect-summary",
                spirv: if use_fp16 {
                    blobs::FUSED_HOT_DETECT_F16_SUMMARY_COMP
                } else {
                    blobs::FUSED_HOT_DETECT_SUMMARY_COMP
                },
                bindings: &hot_bindings,
                push_constant_bytes: 0,
                specialization: &hot_spec,
                frame_slots,
            },
        )
        .map_err(gpu_error)?;

        let update_bindings = with_summary_binding(&UPDATE_BINDINGS);
        let readout_bindings = with_summary_binding(&temporal_out_bindings(false));
        let mut temporal: [Option<ComputePipeline>; 3] = [None, None, None];
        let mut readout: [Option<ComputePipeline>; 3] = [None, None, None];
        for (index, (update_slot, readout_slot)) in temporal.iter_mut().zip(readout.iter_mut()).enumerate() {
            let sampler_value = u32::try_from(index).unwrap_or(0);
            if self.pipelines.anchor_update[index].is_some() {
                *update_slot = Some(
                    create_sampler_pipeline(
                        context,
                        "denoise-fused-update-summary",
                        blobs::FUSED_ANCHOR_UPDATE_SUMMARY_COMP,
                        &update_bindings,
                        frame_slots,
                        UPDATE_WG_SIZE,
                        UPDATE_WG_SIZE,
                        sampler_value,
                    )
                    .map_err(gpu_error)?,
                );
            }
            if self.pipelines.temporal_out_cell[index].is_some() {
                *readout_slot = Some(
                    create_sampler_pipeline(
                        context,
                        "denoise-fused-temporal-cell-summary",
                        blobs::FUSED_OUTPUT_TEMPORAL_ONLY_CELL_SUMMARY_COMP,
                        &readout_bindings,
                        frame_slots,
                        TEMPORAL_OUT_WG_X,
                        TEMPORAL_OUT_WG_Y,
                        sampler_value,
                    )
                    .map_err(gpu_error)?,
                );
            }
        }
        let spatial = SpatialTwins::new(context, frame_slots).map_err(gpu_error)?;

        for stage in DenoiseSummaryStage::ALL {
            // Поле `i` сбрасывает нить `i`: нитей в группе не меньше, чем полей.
            if (stage.group_invocations() as usize) < stage.field_names().len() {
                return Err(DenoiseSummaryError::UnsupportedConfig {
                    reason: "рабочая группа стадии меньше числа полей сводки",
                });
            }
        }
        Ok(DenoiseSummaryTwins {
            pipelines: TwinPipelines {
                hot,
                hot_variant: if use_fp16 { "f16" } else { "f32" },
                temporal,
                readout,
                spatial,
            },
            summaries: StageSummaries {
                hot: StageSummary::new(context, frame_slots, DenoiseSummaryStage::Hot)?,
                temporal: StageSummary::new(context, frame_slots, DenoiseSummaryStage::Temporal)?,
                readout: StageSummary::new(context, frame_slots, DenoiseSummaryStage::Readout)?,
                spatial: StageSummary::new(context, frame_slots, DenoiseSummaryStage::Spatial)?,
            },
        })
    }
}

fn gpu_error(error: GpuError) -> DenoiseSummaryError {
    DenoiseSummaryError::Summary(gpu_vulkan::shader_summary::SummaryError::Gpu(error))
}
