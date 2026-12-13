//! Сводка уровней (flight-recorder 01a, стадия `front_levels`, решение владельца FR22) в первом проходе слитого
//! шумодава `fused_raw_hot_pack_*`: при включённом шумодаве работу над уровнями (чёрный, виньетирование, баланс белого)
//! делает он, а не передний проход видоискателя. Поля, словарь и защита от переполнения — общие с передним проходом
//! (`isp_vulkan::viewfinder::front_pass::summary`), здесь — только склейка с [`FusedDenoiser`]:
//! * близнецы пайплайнов `fused_raw_*_summary.comp` и буферы сводки строятся ТОЛЬКО по запросу
//!   ([`FusedDenoiser::ensure_raw_levels_summary`]); [`FusedDenoiser::new`] их не строит — число пайплайнов без слоя сводки
//!   не меняется (32 у профиля `All`, 20 у `ViewfinderRaw`);
//! * кадр выбирает исполнение явным [`FrontSummary`]; прежние методы записи — это `Off`;
//! * сводка считается на уровневой части прохода 1a, ДО поиска горячих пикселей, поэтому не зависит от решений шумодава;
//! * ожидающая сводка слота не переживает кадр без сводки, откат отправки (`note_frame_not_submitted`), сбой записи и
//!   повторную запись слота.

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, LocalSize, WorkgroupCount};
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout};
use isp_vulkan::plane_meaning::PlaneMeaningBindings;
use isp_vulkan::quality::QualityError;
use isp_vulkan::viewfinder::front_pass::summary::{
    FrontLevelsCollect, FrontLevelsDispatch, FrontLevelsFlavor, FrontLevelsPlan, FrontLevelsProducer,
    FrontLevelsSampling, FrontLevelsSummaryBuffers, FrontLevelsSummaryError, FrontSummary, check_workgroup_fits_fields,
    plan_levels_summary,
};
use isp_vulkan::viewfinder::front_pass::summary_pipelines::{
    FrontLevelsPassVariant, FrontLevelsTwinDesc, FrontLevelsTwinLabels, FrontLevelsTwinSet, FrontLevelsTwinSpirv,
};
use isp_vulkan::viewfinder::{PreviewGridPlan, PreviewSamplingMode};

use super::denoise_summary::RawFrameSummaries;
use super::pipelines::{PASS1_RAW_WG_X, PASS1_RAW_WG_Y};
use super::raw_path::FusedRawFrame;
use super::still_path::FusedSpatialStage;
use super::{FusedDenoiser, InlineAlignmentHook};
use crate::shaders::blobs;

/// Близнецы обоих режимов выборки + буферы сводки по слотам (живут в [`RawState`]).
pub(crate) struct RawLevelsSummary {
    native: FrontLevelsTwinSet,
    area: FrontLevelsTwinSet,
    buffers: FrontLevelsSummaryBuffers,
}

const NATIVE_LABELS: FrontLevelsTwinLabels = FrontLevelsTwinLabels {
    raw10: "denoise-fused-raw10-pack-summary",
    raw16: "denoise-fused-raw16-pack-summary",
    raw10_awb_single: "denoise-fused-raw10-awb-single-summary",
    raw10_awb_general: "denoise-fused-raw10-awb-general-summary",
    raw16_awb_single: "denoise-fused-raw16-awb-single-summary",
    raw16_awb_general: "denoise-fused-raw16-awb-general-summary",
};

const AREA_LABELS: FrontLevelsTwinLabels = FrontLevelsTwinLabels {
    raw10: "denoise-fused-area-raw10-pack-summary",
    raw16: "denoise-fused-area-raw16-pack-summary",
    raw10_awb_single: "denoise-fused-area-raw10-awb-single-summary",
    raw10_awb_general: "denoise-fused-area-raw10-awb-general-summary",
    raw16_awb_single: "denoise-fused-area-raw16-awb-single-summary",
    raw16_awb_general: "denoise-fused-area-raw16-awb-general-summary",
};

impl FusedDenoiser {
    /// Строит близнецы со сводкой уровней и буферы сводки (идемпотентно). Вызывать при ВЗВОДЕ камеры, а не посреди
    /// кадров: сборка пайплайнов на Adreno 740 стоит сотни миллисекунд. Число пайплайнов не зависит от сетки зон
    /// ([`FrontLevelsTwinSet::PIPELINE_COUNT`] на режим выборки, два режима).
    ///
    /// Шумодав без прямого RAW-входа ([`FusedRawConfig`](super::FusedRawConfig) не задан) — [`QualityError::InvalidConfig`].
    pub fn ensure_raw_levels_summary(&mut self) -> Result<(), QualityError> {
        let frame_slots = self.fused_uniforms.len();
        let Some(raw) = self.raw.as_mut() else {
            return Err(QualityError::InvalidConfig {
                what: "сводка уровней шумодава: нет прямого RAW-входа (raw_support не задан)".to_owned(),
            });
        };
        if raw.levels_summary.is_some() {
            return Ok(());
        }
        check_workgroup_fits_fields(PASS1_RAW_WG_X, PASS1_RAW_WG_Y).map_err(map_levels_error)?;
        let buffers = FrontLevelsSummaryBuffers::new(&self.context, frame_slots, FrontLevelsProducer::DenoisePack)
            .map_err(map_levels_error)?;
        let local_size = LocalSize::new(PASS1_RAW_WG_X, PASS1_RAW_WG_Y)?;
        let build = |spirv: FrontLevelsTwinSpirv, labels: FrontLevelsTwinLabels| {
            FrontLevelsTwinSet::new(
                &self.context,
                &FrontLevelsTwinDesc {
                    frame_slots,
                    local_size,
                    // Привязки 1..=7 прохода 1a: параметры переднего прохода, четыре выхода, кадр, карта виньетирования.
                    bindings_after_source: &[
                        BindingKind::UniformBuffer,
                        BindingKind::StorageImageWrite,
                        BindingKind::StorageImageWrite,
                        BindingKind::StorageImageWrite,
                        BindingKind::StorageImageWrite,
                        BindingKind::UniformBuffer,
                        PlaneMeaningBindings::LENS_SHADING_MAP_KIND,
                    ],
                    spirv,
                    labels,
                },
            )
        };
        let native = build(
            FrontLevelsTwinSpirv {
                raw10: blobs::FUSED_RAW_HOT_PACK_RAW10_SUMMARY_COMP,
                raw16: blobs::FUSED_RAW_HOT_PACK_RAW16_SUMMARY_COMP,
                raw10_awb: blobs::FUSED_RAW_HOT_PACK_RAW10_AWB_SUMMARY_COMP,
                raw16_awb: blobs::FUSED_RAW_HOT_PACK_RAW16_AWB_SUMMARY_COMP,
            },
            NATIVE_LABELS,
        )?;
        let area = build(
            FrontLevelsTwinSpirv {
                raw10: blobs::FUSED_RAW_AREA_HOT_PACK_RAW10_SUMMARY_COMP,
                raw16: blobs::FUSED_RAW_AREA_HOT_PACK_RAW16_SUMMARY_COMP,
                raw10_awb: blobs::FUSED_RAW_AREA_HOT_PACK_RAW10_AWB_SUMMARY_COMP,
                raw16_awb: blobs::FUSED_RAW_AREA_HOT_PACK_RAW16_AWB_SUMMARY_COMP,
            },
            AREA_LABELS,
        )?;
        raw.levels_summary = Some(RawLevelsSummary { native, area, buffers });
        Ok(())
    }

    /// Заранее проверяет, что сетка зон `grid` годится для кадра в сетке превью `preview_grid`: той же функцией, которой
    /// запись кадра отвергает запрос ([`plan_levels_summary`]). Не требует ни близнецов, ни самого шумодава (размер
    /// рабочей группы прохода 1a — константа), ничего не записывает. Отказ `GridTooCoarse` — сумма поля зоны не
    /// поместилась бы в 32 бита; вызывающий при отказе пишет кадр без сводки.
    pub fn check_raw_levels_summary_grid(
        grid: SummaryGrid,
        preview_grid: &PreviewGridPlan,
    ) -> Result<(), FrontLevelsSummaryError> {
        plan_levels_summary(
            FrontLevelsProducer::DenoisePack,
            FrontSummary::Collect(grid),
            FrontLevelsDispatch {
                output_cells: (preview_grid.output_cells.width, preview_grid.output_cells.height),
                local_cells: (PASS1_RAW_WG_X, PASS1_RAW_WG_Y),
                sampling: FrontLevelsSampling::of_preview(preview_grid.sampling),
            },
        )
        .map(|_plan| ())
    }

    /// Построены ли близнецы со сводкой ([`Self::ensure_raw_levels_summary`]).
    pub fn has_raw_levels_summary(&self) -> bool {
        self.raw.as_ref().is_some_and(|raw| raw.levels_summary.is_some())
    }

    /// Собирает сводку уровней слота (после fence) в `readout` (приёмник выделяется читателем один раз; здесь память не
    /// выделяется). Близнецы не построены — [`QualityError::InvalidConfig`] (отдельный случай, а не «нечего собирать»);
    /// кадр без сводки, уже собранная или отброшенная — [`FrontLevelsCollect::NothingPending`].
    pub fn collect_raw_levels_summary(
        &mut self,
        frame_slot: usize,
        readout: &mut SummaryReadout,
    ) -> Result<FrontLevelsCollect, QualityError> {
        let summary = self
            .raw
            .as_mut()
            .and_then(|raw| raw.levels_summary.as_mut())
            .ok_or_else(not_built_error)?;
        summary.buffers.collect(frame_slot, readout).map_err(map_levels_error)
    }

    /// Сырые накопители слота — для тестов выключенной сводки.
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_raw_levels_summary_accumulators_for_tests(
        &self,
        frame_slot: usize,
        destination: &mut [u32],
    ) -> Result<(), QualityError> {
        let summary = self
            .raw
            .as_ref()
            .and_then(|raw| raw.levels_summary.as_ref())
            .ok_or_else(not_built_error)?;
        summary
            .buffers
            .read_raw_accumulators_for_tests(frame_slot, destination)
            .map_err(map_levels_error)
    }

    /// Как [`FusedDenoiser::record_from_raw_with_alignment`], с выбором сводки уровней кадра. `Off` — прежний путь.
    pub fn record_from_raw_with_alignment_and_summary(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        inline_align: Option<InlineAlignmentHook<'_>>,
        summary: FrontSummary,
    ) -> Result<isp_vulkan::normalized_plane::CleanedMosaic<'_>, QualityError> {
        self.record_raw_summarized(
            command_buffer,
            raw_frame,
            None,
            inline_align,
            FusedSpatialStage::FullSpatial,
            RawFrameSummaries::levels_only(summary),
        )
    }

    /// Как [`FusedDenoiser::record_preview_raw_with_alignment`], с выбором сводки уровней кадра. `Off` — прежний путь.
    pub fn record_preview_raw_with_alignment_and_summary(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        preview_grid: &PreviewGridPlan,
        inline_align: Option<InlineAlignmentHook<'_>>,
        summary: FrontSummary,
    ) -> Result<isp_vulkan::normalized_plane::CleanedMosaic<'_>, QualityError> {
        self.record_raw_summarized(
            command_buffer,
            raw_frame,
            Some(preview_grid),
            inline_align,
            FusedSpatialStage::FullSpatial,
            RawFrameSummaries::levels_only(summary),
        )
    }

    /// Прежний внутренний вход записи RAW-кадра: без сводки (`Off`).
    pub(super) fn record_raw_inner(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        preview_grid: Option<&PreviewGridPlan>,
        inline_align: Option<InlineAlignmentHook<'_>>,
        stage: FusedSpatialStage,
    ) -> Result<isp_vulkan::normalized_plane::CleanedMosaic<'_>, QualityError> {
        self.record_raw_summarized(
            command_buffer,
            raw_frame,
            preview_grid,
            inline_align,
            stage,
            RawFrameSummaries::NONE,
        )
    }

    // --- Крючки `record_raw_summarized` / `execute_raw_frame` / `collect_raw_slot` / `note_frame_not_submitted` ---

    /// Фаза 1 записи кадра (без мутаций): решает, что кадр делает со сводкой. Запрос без построенных близнецов и слишком
    /// крупная сетка отвергаются ДО записи команд (и до того, как шумодав забрал факты кадра).
    pub(super) fn plan_raw_levels_summary(
        &self,
        request: FrontSummary,
        active_cells: (u32, u32),
        sampling: PreviewSamplingMode,
    ) -> Result<FrontLevelsPlan, QualityError> {
        let Some(summary) = self.raw.as_ref().and_then(|raw| raw.levels_summary.as_ref()) else {
            return match request {
                FrontSummary::Off => Ok(FrontLevelsPlan::Plain),
                FrontSummary::Collect(_) | FrontSummary::VariantWithSummaryDisabled => Err(not_built_error()),
            };
        };
        summary
            .buffers
            .plan(
                request,
                FrontLevelsDispatch {
                    output_cells: active_cells,
                    local_cells: (PASS1_RAW_WG_X, PASS1_RAW_WG_Y),
                    sampling: FrontLevelsSampling::of_preview(sampling),
                },
            )
            .map_err(map_levels_error)
    }

    /// Пайплайн прохода 1a кадра: обычный или близнец со сводкой.
    pub(super) fn raw_pass_pipeline(
        &self,
        plan: &FrontLevelsPlan,
        variant: FrontLevelsPassVariant<'_>,
    ) -> Result<&ComputePipeline, QualityError> {
        match plan.flavor() {
            FrontLevelsFlavor::Plain => Ok(self
                .pipelines
                .raw_hot_pack
                .as_ref()
                .ok_or_else(|| QualityError::InvalidConfig {
                    what: "RAW-пайплайны не созданы".to_owned(),
                })?
                .select(variant.sampling, variant.source, variant.awb, variant.layout)),
            FrontLevelsFlavor::SummaryTwin => {
                let summary = self.levels_summary_ref()?;
                let twins = match FrontLevelsSampling::of_preview(variant.sampling) {
                    FrontLevelsSampling::Native => &summary.native,
                    FrontLevelsSampling::Area => &summary.area,
                };
                Ok(twins.select(variant.source, variant.awb, variant.layout))
            }
        }
    }

    /// Добавляет к записям привязок прохода 1a буфер сводки слота (только у близнеца).
    pub(super) fn push_raw_levels_summary_binding(
        &self,
        plan: &FrontLevelsPlan,
        variant: FrontLevelsPassVariant<'_>,
        frame_slot: usize,
        writes: &mut Vec<BindingWrite>,
    ) -> Result<(), QualityError> {
        if plan.flavor() == FrontLevelsFlavor::SummaryTwin {
            let summary = self.levels_summary_ref()?;
            let twins = match FrontLevelsSampling::of_preview(variant.sampling) {
                FrontLevelsSampling::Native => &summary.native,
                FrontLevelsSampling::Area => &summary.area,
            };
            let resource = summary.buffers.binding(frame_slot).map_err(map_levels_error)?;
            writes.push(twins.summary_write(variant.awb, resource));
        }
        Ok(())
    }

    /// Привязка и dispatch прохода 1a вместе со сводкой: заголовок и обнуление → dispatch → барьер чтения хоста. Кадр
    /// без сводки снимает ожидающую сводку слота. Ошибка dispatch после начала записи сводки снимает ожидание.
    pub(super) fn record_raw_pass1_dispatch(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        plan: &FrontLevelsPlan,
        variant: FrontLevelsPassVariant<'_>,
        writes: &[BindingWrite],
        groups: WorkgroupCount,
    ) -> Result<(), QualityError> {
        if let Some(summary) = self.raw.as_mut().and_then(|raw| raw.levels_summary.as_mut()) {
            summary
                .buffers
                .record_begin(command_buffer, frame_slot, plan)
                .map_err(map_levels_error)?;
        }
        let dispatched = self.bind_and_dispatch_pass1(command_buffer, frame_slot, plan, variant, writes, groups);
        if let Some(summary) = self.raw.as_mut().and_then(|raw| raw.levels_summary.as_mut()) {
            match &dispatched {
                Ok(()) => summary
                    .buffers
                    .record_end(command_buffer, frame_slot)
                    .map_err(map_levels_error)?,
                Err(_) => summary.buffers.discard_pending(frame_slot).map_err(map_levels_error)?,
            }
        }
        dispatched
    }

    fn bind_and_dispatch_pass1(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        plan: &FrontLevelsPlan,
        variant: FrontLevelsPassVariant<'_>,
        writes: &[BindingWrite],
        groups: WorkgroupCount,
    ) -> Result<(), QualityError> {
        match plan.flavor() {
            FrontLevelsFlavor::Plain => {
                let pipeline = self
                    .pipelines
                    .raw_hot_pack
                    .as_mut()
                    .ok_or_else(|| QualityError::InvalidConfig {
                        what: "RAW-пайплайны не созданы".to_owned(),
                    })?
                    .select_mut(variant.sampling, variant.source, variant.awb, variant.layout);
                pipeline.bind(frame_slot, writes)?;
                pipeline.record_dispatch(command_buffer, frame_slot, &[], groups)?;
            }
            FrontLevelsFlavor::SummaryTwin => {
                let summary = self
                    .raw
                    .as_mut()
                    .and_then(|raw| raw.levels_summary.as_mut())
                    .ok_or_else(not_built_error)?;
                let twins = match FrontLevelsSampling::of_preview(variant.sampling) {
                    FrontLevelsSampling::Native => &mut summary.native,
                    FrontLevelsSampling::Area => &mut summary.area,
                };
                let pipeline = twins.select_mut(variant.source, variant.awb, variant.layout);
                pipeline.bind(frame_slot, writes)?;
                pipeline.record_dispatch(command_buffer, frame_slot, &[], groups)?;
            }
        }
        Ok(())
    }

    /// Кадр слота не отправлен или запись сорвалась: ожидающая сводка снимается без чтения.
    pub(super) fn discard_raw_levels_summary_pending(&mut self, frame_slot: usize) {
        if frame_slot >= self.fused_uniforms.len() {
            return;
        }
        if let Some(summary) = self.raw.as_mut().and_then(|raw| raw.levels_summary.as_mut()) {
            // Слот проверен выше: единственная причина ошибки (слот вне кольца) исключена.
            let discarded = summary.buffers.discard_pending(frame_slot);
            debug_assert!(
                discarded.is_ok(),
                "слот {frame_slot} проверен, сброс сводки не может отказать"
            );
        }
    }

    /// После fence слота: освобождает наборы дескрипторов близнецов (параллельно обычным).
    pub(super) fn release_raw_levels_summary_slot_after_fence(&self, frame_slot: usize) -> Result<(), QualityError> {
        if let Some(summary) = self.raw.as_ref().and_then(|raw| raw.levels_summary.as_ref()) {
            summary.native.release_slot_after_fence(frame_slot)?;
            summary.area.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }

    fn levels_summary_ref(&self) -> Result<&RawLevelsSummary, QualityError> {
        self.raw
            .as_ref()
            .and_then(|raw| raw.levels_summary.as_ref())
            .ok_or_else(not_built_error)
    }
}

fn not_built_error() -> QualityError {
    map_levels_error(FrontLevelsSummaryError::NotBuilt {
        hint: "сначала FusedDenoiser::ensure_raw_levels_summary",
    })
}

/// Ошибка сводки уровней → ошибка шумодава: Vulkan остаётся Vulkan, конфигурация — `InvalidConfig`, остальное —
/// неверный вход.
fn map_levels_error(error: FrontLevelsSummaryError) -> QualityError {
    match error.into_gpu_error() {
        Ok(gpu) => QualityError::Gpu(gpu),
        Err(
            other @ (FrontLevelsSummaryError::NotBuilt { .. }
            | FrontLevelsSummaryError::UnsupportedConfig { .. }
            | FrontLevelsSummaryError::WorkgroupTooSmall { .. }),
        ) => QualityError::InvalidConfig {
            what: format!("сводка уровней шумодава: {other}"),
        },
        Err(other) => QualityError::InvalidInput {
            what: format!("сводка уровней шумодава: {other}"),
        },
    }
}
