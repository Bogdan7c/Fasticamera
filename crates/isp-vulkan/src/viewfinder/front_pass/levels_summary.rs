//! Сводка уровней (flight-recorder 01a, стадия `front_levels`) в продуктовом переднем проходе: владелец близнецов
//! пайплайнов, буферов сводки и учёта ожидающих сводок слотов. Подключается к [`ViewfinderFrontPass`] крючками в
//! `record_inner`/`collect`/`note_frame_not_submitted`; всё остальное — здесь.
//!
//! Словарь стадии, буферы и защита от переполнения — [`super::summary`]; пайплайны-близнецы — [`super::summary_pipelines`].
//!
//! # Правила
//! * близнецы строятся ТОЛЬКО по запросу ([`ViewfinderFrontPass::ensure_levels_summary`]); `ViewfinderFrontPass::new`
//!   их не строит, поэтому число пайплайнов без слоя сводки не меняется;
//! * кадр выбирает исполнение явным [`FrontSummary`]; прежние методы записи — это `Off`;
//! * смена сетки зон пайплайнов не добавляет: сетка живёт в заголовке буфера, а не в шейдере;
//! * близнецы есть только у ячейкового выхода `CellImageDn` (шейдеры `viewfinder_front_cell_*`).

use ash::vk;
use gpu_vulkan::compute::{BindingKind, BindingWrite, ComputePipeline, WorkgroupCount};
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout};

use super::summary::{
    FrontLevelsCollect, FrontLevelsDispatch, FrontLevelsFlavor, FrontLevelsPlan, FrontLevelsProducer,
    FrontLevelsSampling, FrontLevelsSummaryBuffers, FrontLevelsSummaryError, FrontSummary, check_workgroup_fits_fields,
    plan_levels_summary,
};
use super::summary_pipelines::{
    FrontLevelsPassVariant, FrontLevelsTwinDesc, FrontLevelsTwinLabels, FrontLevelsTwinSet, FrontLevelsTwinSpirv,
};
use super::{FrontPassOutputStorage, ViewfinderFrontFrame, ViewfinderFrontPass};
use crate::normalized_plane::CleanedMosaic;
use crate::quality::mosaic_stage::MosaicStageSlot;
use crate::shaders::blobs;
use crate::viewfinder::error::ViewfinderError;
use crate::viewfinder::preview_grid::{PreviewGridPlan, PreviewSamplingMode};

/// Близнецы обоих режимов выборки + буферы сводки по слотам.
pub(super) struct FrontPassLevelsSummary {
    native: FrontLevelsTwinSet,
    area: FrontLevelsTwinSet,
    buffers: FrontLevelsSummaryBuffers,
}

const NATIVE_LABELS: FrontLevelsTwinLabels = FrontLevelsTwinLabels {
    raw10: "isp-vf-front-raw10-summary",
    raw16: "isp-vf-front-raw16-summary",
    raw10_awb_single: "isp-vf-front-raw10-awb-single-summary",
    raw10_awb_general: "isp-vf-front-raw10-awb-general-summary",
    raw16_awb_single: "isp-vf-front-raw16-awb-single-summary",
    raw16_awb_general: "isp-vf-front-raw16-awb-general-summary",
};

const AREA_LABELS: FrontLevelsTwinLabels = FrontLevelsTwinLabels {
    raw10: "isp-vf-front-area-raw10-summary",
    raw16: "isp-vf-front-area-raw16-summary",
    raw10_awb_single: "isp-vf-front-area-raw10-awb-single-summary",
    raw10_awb_general: "isp-vf-front-area-raw10-awb-general-summary",
    raw16_awb_single: "isp-vf-front-area-raw16-awb-single-summary",
    raw16_awb_general: "isp-vf-front-area-raw16-awb-general-summary",
};

impl ViewfinderFrontPass {
    /// Строит близнецы со сводкой уровней и буферы сводки (идемпотентно). Вызывать при ВЗВОДЕ камеры, а не посреди
    /// кадров: сборка пайплайнов на Adreno 740 стоит сотни миллисекунд. [`ViewfinderFrontPass::new`] их не строит —
    /// слой сводки выключен по умолчанию и тогда не стоит ничего. Число пайплайнов не зависит от сетки зон
    /// ([`FrontLevelsTwinSet::PIPELINE_COUNT`] на режим выборки, два режима).
    ///
    /// Отказы различимы: хранилище не `CellImageDn` или рабочая группа меньше числа полей — конфигурация, которой
    /// близнецы не обслуживают.
    pub fn ensure_levels_summary(&mut self) -> Result<(), ViewfinderError> {
        if self.levels_summary.is_some() {
            return Ok(());
        }
        if self.config.output_storage != FrontPassOutputStorage::CellImageDn {
            return Err(map_levels_error(FrontLevelsSummaryError::UnsupportedConfig {
                reason: "близнецы есть только у ячейкового выхода CellImageDn",
            }));
        }
        check_workgroup_fits_fields(self.local_size.x.get(), self.local_size.y.get()).map_err(map_levels_error)?;
        let buffers =
            FrontLevelsSummaryBuffers::new(&self.context, self.config.frame_slots, FrontLevelsProducer::FrontPass)
                .map_err(map_levels_error)?;
        let native = self.build_twin_set(
            FrontLevelsTwinSpirv {
                raw10: blobs::VIEWFINDER_FRONT_CELL_RAW10_SUMMARY_COMP,
                raw16: blobs::VIEWFINDER_FRONT_CELL_RAW16_SUMMARY_COMP,
                raw10_awb: blobs::VIEWFINDER_FRONT_CELL_RAW10_AWB_SUMMARY_COMP,
                raw16_awb: blobs::VIEWFINDER_FRONT_CELL_RAW16_AWB_SUMMARY_COMP,
            },
            NATIVE_LABELS,
        )?;
        let area = self.build_twin_set(
            FrontLevelsTwinSpirv {
                raw10: blobs::VIEWFINDER_FRONT_CELL_AREA_RAW10_SUMMARY_COMP,
                raw16: blobs::VIEWFINDER_FRONT_CELL_AREA_RAW16_SUMMARY_COMP,
                raw10_awb: blobs::VIEWFINDER_FRONT_CELL_AREA_RAW10_AWB_SUMMARY_COMP,
                raw16_awb: blobs::VIEWFINDER_FRONT_CELL_AREA_RAW16_AWB_SUMMARY_COMP,
            },
            AREA_LABELS,
        )?;
        self.levels_summary = Some(FrontPassLevelsSummary { native, area, buffers });
        Ok(())
    }

    /// Заранее проверяет, что сетка зон `grid` годится для кадра в сетке превью `preview_grid`: той же функцией, которой
    /// запись кадра отвергает запрос ([`plan_levels_summary`]). Ничего не записывает и не требует близнецов. Отказ
    /// `GridTooCoarse` — сумма поля зоны не поместилась бы в 32 бита. Вызывающий, для которого сводка лишь наблюдение
    /// за кадром, проверяет запрос здесь и при отказе пишет кадр без сводки: запись с отвергнутым запросом провалила бы
    /// сам кадр.
    pub fn check_levels_summary_grid(
        &self,
        grid: SummaryGrid,
        preview_grid: &PreviewGridPlan,
    ) -> Result<(), FrontLevelsSummaryError> {
        plan_levels_summary(
            FrontLevelsProducer::FrontPass,
            FrontSummary::Collect(grid),
            FrontLevelsDispatch {
                output_cells: (preview_grid.output_cells.width, preview_grid.output_cells.height),
                local_cells: (self.local_size.x.get(), self.local_size.y.get()),
                sampling: FrontLevelsSampling::of_preview(preview_grid.sampling),
            },
        )
        .map(|_plan| ())
    }

    /// Построены ли близнецы со сводкой ([`Self::ensure_levels_summary`]).
    pub fn has_levels_summary(&self) -> bool {
        self.levels_summary.is_some()
    }

    /// Записывает передний проход в сетке превью (как [`ViewfinderFrontPass::record_preview_grid`]) с выбором сводки
    /// уровней кадра. `FrontSummary::Off` — ровно прежний путь.
    pub fn record_preview_grid_with_summary(
        &mut self,
        command_buffer: vk::CommandBuffer,
        input: &ViewfinderFrontFrame<'_>,
        preview_grid: &PreviewGridPlan,
        summary: FrontSummary,
    ) -> Result<CleanedMosaic<'_>, ViewfinderError> {
        if self.config.output_storage != FrontPassOutputStorage::CellImageDn {
            return Err(ViewfinderError::InvalidConfig {
                what: "сетка превью PreviewGridPlan требует FrontPassOutputStorage::CellImageDn".to_owned(),
            });
        }
        self.record_inner(
            command_buffer,
            input,
            MosaicStageSlot::Empty,
            Some(preview_grid),
            summary,
        )
    }

    /// Собирает сводку уровней слота (после fence) в `readout` (приёмник выделяется читателем один раз; здесь память не
    /// выделяется). Близнецы не построены — [`ViewfinderError::InvalidConfig`] (это отдельный случай, а не «нечего
    /// собирать»); кадр без сводки, уже собранная или отброшенная — [`FrontLevelsCollect::NothingPending`].
    pub fn collect_levels_summary(
        &mut self,
        frame_slot: usize,
        readout: &mut SummaryReadout,
    ) -> Result<FrontLevelsCollect, ViewfinderError> {
        let summary = self.levels_summary.as_mut().ok_or_else(not_built_error)?;
        summary.buffers.collect(frame_slot, readout).map_err(map_levels_error)
    }

    /// Сырые накопители слота — для тестов выключенной сводки.
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_raw_levels_summary_accumulators_for_tests(
        &self,
        frame_slot: usize,
        destination: &mut [u32],
    ) -> Result<(), ViewfinderError> {
        let summary = self.levels_summary.as_ref().ok_or_else(not_built_error)?;
        summary
            .buffers
            .read_raw_accumulators_for_tests(frame_slot, destination)
            .map_err(map_levels_error)
    }

    fn build_twin_set(
        &self,
        spirv: FrontLevelsTwinSpirv,
        labels: FrontLevelsTwinLabels,
    ) -> Result<FrontLevelsTwinSet, ViewfinderError> {
        Ok(FrontLevelsTwinSet::new(
            &self.context,
            &FrontLevelsTwinDesc {
                frame_slots: self.config.frame_slots,
                local_size: self.local_size,
                // Привязки 1..=3 переднего прохода: параметры, ячейковый выход, карта виньетирования.
                bindings_after_source: &[
                    BindingKind::UniformBuffer,
                    BindingKind::StorageImageWrite,
                    BindingKind::ReadOnlyStorageBuffer,
                ],
                spirv,
                labels,
            },
        )?)
    }

    // --- Крючки `record_inner`/`collect`/`note_frame_not_submitted` ---

    /// Фаза 1 записи кадра (без мутаций): решает, что кадр делает со сводкой. Запрос без построенных близнецов и
    /// слишком крупная сетка отвергаются ДО записи команд.
    pub(super) fn plan_levels_summary(
        &self,
        request: FrontSummary,
        dispatch_cells: (u32, u32),
        sampling: PreviewSamplingMode,
    ) -> Result<FrontLevelsPlan, ViewfinderError> {
        let Some(summary) = self.levels_summary.as_ref() else {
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
                    output_cells: dispatch_cells,
                    local_cells: (self.local_size.x.get(), self.local_size.y.get()),
                    sampling: FrontLevelsSampling::of_preview(sampling),
                },
            )
            .map_err(map_levels_error)
    }

    /// Пайплайн кадра: обычный или близнец со сводкой.
    pub(super) fn pass_pipeline(
        &self,
        plan: &FrontLevelsPlan,
        variant: FrontLevelsPassVariant<'_>,
    ) -> Result<&ComputePipeline, ViewfinderError> {
        match plan.flavor() {
            FrontLevelsFlavor::Plain => {
                self.pipelines
                    .select(variant.source, variant.awb, variant.layout, variant.sampling)
            }
            FrontLevelsFlavor::SummaryTwin => {
                let twins = self.twin_set(variant.sampling)?;
                Ok(twins.select(variant.source, variant.awb, variant.layout))
            }
        }
    }

    /// Тот же выбор, изменяемый (привязка наборов дескрипторов).
    pub(super) fn pass_pipeline_mut(
        &mut self,
        plan: &FrontLevelsPlan,
        variant: FrontLevelsPassVariant<'_>,
    ) -> Result<&mut ComputePipeline, ViewfinderError> {
        match plan.flavor() {
            FrontLevelsFlavor::Plain => {
                self.pipelines
                    .select_mut(variant.source, variant.awb, variant.layout, variant.sampling)
            }
            FrontLevelsFlavor::SummaryTwin => {
                let summary = self.levels_summary.as_mut().ok_or_else(not_built_error)?;
                let twins = match FrontLevelsSampling::of_preview(variant.sampling) {
                    FrontLevelsSampling::Native => &mut summary.native,
                    FrontLevelsSampling::Area => &mut summary.area,
                };
                Ok(twins.select_mut(variant.source, variant.awb, variant.layout))
            }
        }
    }

    /// Добавляет к записям привязок прохода буфер сводки слота (только у близнеца).
    pub(super) fn push_levels_summary_binding(
        &self,
        plan: &FrontLevelsPlan,
        variant: FrontLevelsPassVariant<'_>,
        frame_slot: usize,
        writes: &mut Vec<BindingWrite>,
    ) -> Result<(), ViewfinderError> {
        if plan.flavor() == FrontLevelsFlavor::SummaryTwin {
            let twins = self.twin_set(variant.sampling)?;
            let resource = self
                .levels_summary
                .as_ref()
                .ok_or_else(not_built_error)?
                .buffers
                .binding(frame_slot)
                .map_err(map_levels_error)?;
            writes.push(twins.summary_write(variant.awb, resource));
        }
        Ok(())
    }

    /// Dispatch прохода вместе со сводкой: заголовок и обнуление → dispatch → барьер чтения хоста. Кадр без сводки
    /// снимает ожидающую сводку слота. Ошибка dispatch после начала записи сводки снимает ожидание (кадр не уйдёт).
    pub(super) fn record_pass_dispatch(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        plan: &FrontLevelsPlan,
        variant: FrontLevelsPassVariant<'_>,
        groups: WorkgroupCount,
    ) -> Result<(), ViewfinderError> {
        if let Some(summary) = self.levels_summary.as_mut() {
            summary
                .buffers
                .record_begin(command_buffer, frame_slot, plan)
                .map_err(map_levels_error)?;
        }
        let dispatched = self
            .pass_pipeline(plan, variant)
            .and_then(|pipeline| Ok(pipeline.record_dispatch(command_buffer, frame_slot, &[], groups)?));
        if let Some(summary) = self.levels_summary.as_mut() {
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

    /// Кадр слота не отправлен: ожидающая сводка снимается без чтения.
    pub(super) fn discard_levels_summary_pending(&mut self, frame_slot: usize) {
        if frame_slot >= self.slots.len() {
            return;
        }
        if let Some(summary) = self.levels_summary.as_mut() {
            // Слот проверен выше: единственная причина ошибки (слот вне кольца) исключена.
            let discarded = summary.buffers.discard_pending(frame_slot);
            debug_assert!(
                discarded.is_ok(),
                "слот {frame_slot} проверен, сброс сводки не может отказать"
            );
        }
    }

    /// После fence слота: освобождает наборы дескрипторов близнецов (параллельно обычным).
    pub(super) fn release_levels_summary_slot_after_fence(&self, frame_slot: usize) -> Result<(), ViewfinderError> {
        if let Some(summary) = self.levels_summary.as_ref() {
            summary.native.release_slot_after_fence(frame_slot)?;
            summary.area.release_slot_after_fence(frame_slot)?;
        }
        Ok(())
    }

    fn twin_set(&self, sampling: PreviewSamplingMode) -> Result<&FrontLevelsTwinSet, ViewfinderError> {
        let summary = self.levels_summary.as_ref().ok_or_else(not_built_error)?;
        Ok(match FrontLevelsSampling::of_preview(sampling) {
            FrontLevelsSampling::Native => &summary.native,
            FrontLevelsSampling::Area => &summary.area,
        })
    }
}

fn not_built_error() -> ViewfinderError {
    map_levels_error(FrontLevelsSummaryError::NotBuilt {
        hint: "сначала ViewfinderFrontPass::ensure_levels_summary",
    })
}

/// Ошибка сводки уровней → ошибка переднего прохода: Vulkan остаётся Vulkan, остальное — неверная конфигурация.
fn map_levels_error(error: FrontLevelsSummaryError) -> ViewfinderError {
    match error.into_gpu_error() {
        Ok(gpu) => ViewfinderError::Gpu(gpu),
        Err(other) => ViewfinderError::InvalidConfig {
            what: format!("сводка уровней: {other}"),
        },
    }
}
