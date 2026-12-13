//! Запись стадий шумодава со сводкой в кадр, запрос и сбор — методы `FusedDenoiser`.
//!
//! Жизнь кадра: [`FusedDenoiser::plan_denoise_summaries`] (до любых мутаций) → `begin` (снимает ожидания слота) →
//! `dispatch_*` вместо обычных `bind` + `record_dispatch` в проходах → `end`. После fence слота —
//! [`FusedDenoiser::collect_denoise_summaries`].

use ash::vk;
use denoise_model::{FusedSpatialMode, HistorySampler};
use gpu_vulkan::compute::{BindingWrite, ComputePipeline, DescriptorResource, WorkgroupCount};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryZoneMap};
use isp_vulkan::normalized_plane::CleanedMosaic;
use isp_vulkan::quality::QualityError;
use isp_vulkan::viewfinder::PreviewGridPlan;

use super::error::DenoiseSummaryError;
use super::fields::{DenoiseSummaryStage, stage_dispatch_shape, zone_sum_overflow};
use super::frame::{DenoiseSummaryCollect, DenoiseSummaryReadouts, DenoiseSummaryRequest, RawFrameSummaries};
use super::stage_buffers::StageRecording;
use super::twins::sampler_variant_name;
use crate::fused::pipelines::sampler_index;
use crate::fused::{FusedDenoiser, FusedRawFrame, InlineAlignmentHook};

const NOT_BUILT_HINT: &str = "сначала FusedDenoiser::ensure_denoise_summaries (и для текущей выборки истории)";

impl FusedDenoiser {
    /// Как [`FusedDenoiser::record_from_raw_with_alignment`], с выбором сводок кадра (уровни и стадии шумодава).
    /// [`RawFrameSummaries::NONE`] — прежний путь.
    pub fn record_from_raw_with_summaries(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        inline_align: Option<InlineAlignmentHook<'_>>,
        summaries: RawFrameSummaries,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_summarized(
            command_buffer,
            raw_frame,
            None,
            inline_align,
            crate::FusedSpatialStage::FullSpatial,
            summaries,
        )
    }

    /// Как [`FusedDenoiser::record_preview_raw_with_alignment`], с выбором сводок кадра (уровни и стадии шумодава).
    /// [`RawFrameSummaries::NONE`] — прежний путь.
    pub fn record_preview_raw_with_summaries(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        preview_grid: &PreviewGridPlan,
        inline_align: Option<InlineAlignmentHook<'_>>,
        summaries: RawFrameSummaries,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_summarized(
            command_buffer,
            raw_frame,
            Some(preview_grid),
            inline_align,
            crate::FusedSpatialStage::FullSpatial,
            summaries,
        )
    }

    /// Заранее проверяет, что сетка `grid` годится для кадра с `active_cells` ячеек: той же функцией, которой запись
    /// кадра отвергает запрос. Не требует ни близнецов, ни GPU, ничего не записывает. Отказ
    /// [`DenoiseSummaryError::GridTooCoarse`] — сумма поля зоны не поместилась бы в 32 бита; вызывающий при отказе
    /// пишет кадр без сводок.
    pub fn check_denoise_summary_grid(grid: SummaryGrid, active_cells: (u32, u32)) -> Result<(), DenoiseSummaryError> {
        check_grid_for_all_stages(grid, active_cells)
    }

    /// Собирает сводки слота (после fence И после [`FusedDenoiser::collect_raw_slot`]) в `readouts` (приёмники
    /// выделяются читателем один раз; здесь память не выделяется). Близнецы не построены — [`QualityError::InvalidConfig`]
    /// (отдельный случай, а не «нечего собирать»); стадия, которой на кадре не было, — [`DenoiseStageCollect::NotRun`].
    pub fn collect_denoise_summaries(
        &mut self,
        frame_slot: usize,
        readouts: &mut DenoiseSummaryReadouts,
    ) -> Result<DenoiseSummaryCollect, QualityError> {
        let twins = self.denoise_summary.twins.as_mut().ok_or_else(not_built_error)?;
        let mut collect_stage = |stage: DenoiseSummaryStage| {
            twins
                .summaries
                .stage_mut(stage)
                .collect(frame_slot, readouts.stage_mut(stage))
        };
        Ok(DenoiseSummaryCollect {
            hot: collect_stage(DenoiseSummaryStage::Hot)?,
            temporal: collect_stage(DenoiseSummaryStage::Temporal)?,
            readout: collect_stage(DenoiseSummaryStage::Readout)?,
            spatial: collect_stage(DenoiseSummaryStage::Spatial)?,
        })
    }

    /// Ждёт ли стадия сбора на слоте (для тестов и проверок владельца; близнецов нет — `false`).
    pub fn denoise_summary_is_pending(&self, stage: DenoiseSummaryStage, frame_slot: usize) -> bool {
        self.denoise_summary
            .twins
            .as_ref()
            .is_some_and(|twins| twins.summaries.stage(stage).is_pending(frame_slot))
    }

    /// Сырые накопители стадии слота — для тестов выключенной сводки.
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_denoise_summary_accumulators_for_tests(
        &self,
        stage: DenoiseSummaryStage,
        frame_slot: usize,
        destination: &mut [u32],
    ) -> Result<(), QualityError> {
        let twins = self.denoise_summary.twins.as_ref().ok_or_else(not_built_error)?;
        Ok(twins
            .summaries
            .stage(stage)
            .read_raw_accumulators_for_tests(frame_slot, destination)?)
    }

    // --- Крючки `record_raw_summarized` / проходов / `collect_raw_slot` / `note_frame_not_submitted` ---

    /// Фаза 1 записи кадра (без мутаций): решает, что кадр делает со сводками шумодава. Запрос без построенных близнецов
    /// и слишком крупная сетка отвергаются ДО записи команд (и до того, как шумодав забрал факты кадра).
    pub(in crate::fused) fn plan_denoise_summaries(
        &self,
        request: DenoiseSummaryRequest,
        active_cells: (u32, u32),
    ) -> Result<Option<SummaryGrid>, QualityError> {
        let DenoiseSummaryRequest::Collect(grid) = request else {
            return Ok(None);
        };
        let covered = self
            .denoise_summary
            .twins
            .as_ref()
            .is_some_and(|twins| twins.covers_sampler(self.temporal_params.sampler));
        if !covered {
            return Err(not_built_error());
        }
        check_grid_for_all_stages(grid, active_cells)?;
        Ok(Some(grid))
    }

    /// Начало записи кадра: ожидающие сводки слота прошлых кадров сняты (кадр без сводок не оставляет чужих чисел),
    /// решение кадра запомнено для проходов. Всё, что нашлось ожидающим к этому моменту, — записанные и отправленные,
    /// но не собранные сводки (откаты снимают ожидание сами): они считаются потерянными
    /// ([`FusedDenoiser::denoise_summaries_uncollected_discarded`]).
    pub(in crate::fused) fn begin_denoise_summary_frame(&mut self, frame_slot: usize, grid: Option<SummaryGrid>) {
        if let Some(twins) = self.denoise_summary.twins.as_mut() {
            for stage in DenoiseSummaryStage::ALL {
                twins.summaries.stage_mut(stage).discard_uncollected(frame_slot);
            }
        }
        self.denoise_summary.frame_grid = grid;
    }

    /// Сколько сводок стадий шумодава записано, отправлено и НЕ собрано до записи нового кадра в тот же слот (сумма по
    /// четырём стадиям, за жизнь шумодава; пересоздание шумодава счёт обнуляет). Без счёта такая сводка неотличима от
    /// «стадия не запускалась» (`DenoiseStageCollect::NotRun`). Откаты (не отправлено, сбой записи) не считаются.
    pub fn denoise_summaries_uncollected_discarded(&self) -> u64 {
        self.denoise_summary.twins.as_ref().map_or(0, |twins| {
            DenoiseSummaryStage::ALL
                .into_iter()
                .map(|stage| twins.summaries.stage(stage).uncollected_discarded())
                .sum()
        })
    }

    /// Конец записи кадра (успех или сбой): решение кадра не переживает запись.
    pub(in crate::fused) fn end_denoise_summary_frame(&mut self) {
        self.denoise_summary.frame_grid = None;
    }

    /// Кадр слота не отправлен или запись сорвалась: ожидающие сводки всех стадий снимаются без чтения.
    pub(in crate::fused) fn discard_denoise_summaries_pending(&mut self, frame_slot: usize) {
        if let Some(twins) = self.denoise_summary.twins.as_mut() {
            for stage in DenoiseSummaryStage::ALL {
                twins.summaries.stage_mut(stage).discard(frame_slot);
            }
        }
    }

    /// После fence слота: освобождает наборы дескрипторов близнецов (параллельно обычным).
    pub(in crate::fused) fn release_denoise_summary_slot_after_fence(&self, frame_slot: usize) -> Result<(), GpuError> {
        match self.denoise_summary.twins.as_ref() {
            Some(twins) => twins.release_slot_after_fence(frame_slot),
            None => Ok(()),
        }
    }

    /// Проход 1b: поиск горячих пикселей — обычный пайплайн или близнец со сводкой.
    pub(in crate::fused) fn dispatch_hot_detect(&mut self, dispatch: &StageDispatch<'_>) -> Result<(), QualityError> {
        let StageDispatch {
            command_buffer,
            frame_slot,
            active_cells,
            writes,
            groups,
        } = *dispatch;
        let Some(grid) = self.denoise_summary.frame_grid() else {
            self.pipelines.hot_detect.bind(frame_slot, writes)?;
            self.pipelines
                .hot_detect
                .record_dispatch(command_buffer, frame_slot, &[], groups)?;
            return Ok(());
        };
        let twins = self.denoise_summary.twins.as_mut().ok_or_else(not_built_error)?;
        let (pipeline, summary) = (&mut twins.pipelines.hot, &mut twins.summaries.hot);
        let recording = StageRecording {
            grid,
            active_cells,
            variant: twins.pipelines.hot_variant,
        };
        summary.record(command_buffer, frame_slot, recording, |resource| {
            bind_and_dispatch(
                pipeline,
                command_buffer,
                frame_slot,
                writes,
                DenoiseSummaryStage::Hot,
                resource,
                groups,
            )
        })
    }

    /// Проход 2: обновление памяти — обычный пайплайн выборки `sampler` или близнец со сводкой.
    pub(in crate::fused) fn dispatch_anchor_update(
        &mut self,
        dispatch: &StageDispatch<'_>,
        sampler: HistorySampler,
    ) -> Result<(), QualityError> {
        let StageDispatch {
            command_buffer,
            frame_slot,
            active_cells,
            writes,
            groups,
        } = *dispatch;
        let Some(grid) = self.denoise_summary.frame_grid() else {
            let pipeline = self.pipelines.update_pipeline_mut(sampler)?;
            pipeline.bind(frame_slot, writes)?;
            pipeline.record_dispatch(command_buffer, frame_slot, &[], groups)?;
            return Ok(());
        };
        let twins = self.denoise_summary.twins.as_mut().ok_or_else(not_built_error)?;
        let pipeline = twins.pipelines.temporal[sampler_index(sampler)]
            .as_mut()
            .ok_or_else(not_built_error)?;
        let recording = StageRecording {
            grid,
            active_cells,
            variant: sampler_variant_name(sampler),
        };
        twins
            .summaries
            .temporal
            .record(command_buffer, frame_slot, recording, |resource| {
                bind_and_dispatch(
                    pipeline,
                    command_buffer,
                    frame_slot,
                    writes,
                    DenoiseSummaryStage::Temporal,
                    resource,
                    groups,
                )
            })
    }

    /// Проход 3a: выдача очищенной картинки. Близнец — только у ячейкового выхода (`cell_image`): плоскостной путь
    /// стенда сводок не пишет.
    pub(in crate::fused) fn dispatch_temporal_readout(
        &mut self,
        dispatch: &StageDispatch<'_>,
        output: ReadoutOutput,
        sampler: HistorySampler,
    ) -> Result<(), QualityError> {
        let StageDispatch {
            command_buffer,
            frame_slot,
            active_cells,
            writes,
            groups,
        } = *dispatch;
        let summary_grid = match output {
            ReadoutOutput::CellImage => self.denoise_summary.frame_grid(),
            ReadoutOutput::Plane => None,
        };
        let Some(grid) = summary_grid else {
            let pipeline = self
                .pipelines
                .temporal_out_pipeline_mut(matches!(output, ReadoutOutput::CellImage), sampler)?;
            pipeline.bind(frame_slot, writes)?;
            pipeline.record_dispatch(command_buffer, frame_slot, &[], groups)?;
            return Ok(());
        };
        let twins = self.denoise_summary.twins.as_mut().ok_or_else(not_built_error)?;
        let pipeline = twins.pipelines.readout[sampler_index(sampler)]
            .as_mut()
            .ok_or_else(not_built_error)?;
        let recording = StageRecording {
            grid,
            active_cells,
            variant: sampler_variant_name(sampler),
        };
        twins
            .summaries
            .readout
            .record(command_buffer, frame_slot, recording, |resource| {
                bind_and_dispatch(
                    pipeline,
                    command_buffer,
                    frame_slot,
                    writes,
                    DenoiseSummaryStage::Readout,
                    resource,
                    groups,
                )
            })
    }

    /// Проход 3b: пространственная чистка в режиме `mode` (не `Off`). Близнец — только у ячейкового выхода.
    pub(in crate::fused) fn dispatch_spatial(
        &mut self,
        dispatch: &StageDispatch<'_>,
        output: ReadoutOutput,
        mode: FusedSpatialMode,
    ) -> Result<(), QualityError> {
        let StageDispatch {
            command_buffer,
            frame_slot,
            active_cells,
            writes,
            groups,
        } = *dispatch;
        let summary_grid = match output {
            ReadoutOutput::CellImage => self.denoise_summary.frame_grid(),
            ReadoutOutput::Plane => None,
        };
        let Some(grid) = summary_grid else {
            let set = match output {
                ReadoutOutput::CellImage => self.pipelines.spatial_cell.as_mut(),
                ReadoutOutput::Plane => self.pipelines.spatial_plane.as_mut(),
            };
            let pipeline = set
                .and_then(|set| set.select_mut(mode))
                .ok_or_else(|| QualityError::InvalidConfig {
                    what: "пространственный пайплайн не найден".to_owned(),
                })?;
            pipeline.bind(frame_slot, writes)?;
            pipeline.record_dispatch(command_buffer, frame_slot, &[], groups)?;
            return Ok(());
        };
        let twins = self.denoise_summary.twins.as_mut().ok_or_else(not_built_error)?;
        let (pipeline, variant) = twins.pipelines.spatial.select_mut(mode).ok_or_else(not_built_error)?;
        let recording = StageRecording {
            grid,
            active_cells,
            variant,
        };
        twins
            .summaries
            .spatial
            .record(command_buffer, frame_slot, recording, |resource| {
                bind_and_dispatch(
                    pipeline,
                    command_buffer,
                    frame_slot,
                    writes,
                    DenoiseSummaryStage::Spatial,
                    resource,
                    groups,
                )
            })
    }
}

/// Всё, что проход обычно передаёт в `bind` + `record_dispatch`: командный буфер, слот, активный размер выхода (для зон
/// сводки), записи привязок обычного пайплайна и число групп. Близнец добавляет к записям только буфер сводки.
#[derive(Clone, Copy)]
pub(in crate::fused) struct StageDispatch<'a> {
    pub(in crate::fused) command_buffer: vk::CommandBuffer,
    pub(in crate::fused) frame_slot: usize,
    pub(in crate::fused) active_cells: (u32, u32),
    pub(in crate::fused) writes: &'a [BindingWrite],
    pub(in crate::fused) groups: WorkgroupCount,
}

/// Куда проход пишет результат: от этого зависит, есть ли у прохода близнец со сводкой.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::fused) enum ReadoutOutput {
    /// Образ ячеек `RGBA16F` (прямой RAW-путь): близнец есть.
    CellImage,
    /// `f32`-плоскость (стенд): близнеца нет.
    Plane,
}

/// Наибольшее число записей привязок близнеца: привязки обычного пайплайна плюс буфер сводки. У самой широкой стадии
/// (чтение) буфер сводки — привязка 9, то есть не больше 10 записей; запас до 12 держит рост без аллокации.
const MAX_TWIN_BINDING_WRITES: usize = 12;

/// Записи привязок близнеца: записи обычного прохода плюс буфер сводки в привязке стадии. Лежат в массиве на стеке:
/// близнец идёт на каждом кадре каждой стадии, и куча на горячем пути запрещена (E13).
struct TwinBindingWrites {
    writes: [BindingWrite; MAX_TWIN_BINDING_WRITES],
    count: usize,
}

impl TwinBindingWrites {
    /// Собирает записи `plain` + запись сводки. Не помещается в массив — [`DenoiseSummaryError::TooManyBindings`].
    fn new(
        plain: &[BindingWrite],
        stage: DenoiseSummaryStage,
        summary_resource: DescriptorResource,
    ) -> Result<Self, DenoiseSummaryError> {
        let count = plain.len() + 1;
        if count > MAX_TWIN_BINDING_WRITES {
            return Err(DenoiseSummaryError::TooManyBindings {
                stage,
                writes: count,
                capacity: MAX_TWIN_BINDING_WRITES,
            });
        }
        let summary_write = BindingWrite {
            binding: stage.summary_binding(),
            resource: summary_resource,
        };
        // Хвост массива заполнен записью сводки лишь как начальным значением: наружу отдаётся срез `[..count]`.
        let mut writes = [summary_write; MAX_TWIN_BINDING_WRITES];
        writes[..plain.len()].copy_from_slice(plain);
        Ok(Self { writes, count })
    }

    /// Записи для `bind`: обычные по порядку, буфер сводки последним.
    fn as_slice(&self) -> &[BindingWrite] {
        &self.writes[..self.count]
    }
}

/// Записи привязок прохода плюс буфер сводки в привязке стадии → bind → dispatch.
fn bind_and_dispatch(
    pipeline: &mut ComputePipeline,
    command_buffer: vk::CommandBuffer,
    frame_slot: usize,
    writes: &[BindingWrite],
    stage: DenoiseSummaryStage,
    summary_resource: DescriptorResource,
    groups: WorkgroupCount,
) -> Result<(), QualityError> {
    let with_summary = TwinBindingWrites::new(writes, stage, summary_resource)?;
    pipeline.bind(frame_slot, with_summary.as_slice())?;
    pipeline.record_dispatch(command_buffer, frame_slot, &[], groups)?;
    Ok(())
}

fn not_built_error() -> QualityError {
    DenoiseSummaryError::NotBuilt { hint: NOT_BUILT_HINT }.into()
}

/// Сетка годится для всех четырёх стадий кадра с `active_cells` ячеек: форма dispatch сходится и сумма поля самой
/// большой зоны помещается в `u32`.
fn check_grid_for_all_stages(grid: SummaryGrid, active_cells: (u32, u32)) -> Result<(), DenoiseSummaryError> {
    for stage in DenoiseSummaryStage::ALL {
        let shape = stage_dispatch_shape(stage, active_cells)?;
        let zone_map = SummaryZoneMap::new(grid, shape);
        if let Some(zone_cells) = zone_sum_overflow(stage, &zone_map) {
            return Err(DenoiseSummaryError::GridTooCoarse {
                stage,
                columns: zone_map.columns(),
                rows: zone_map.rows(),
                width: active_cells.0,
                height: active_cells.1,
                zone_cells,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(binding: u32) -> BindingWrite {
        BindingWrite {
            binding,
            resource: DescriptorResource::UniformBuffer {
                buffer: vk::Buffer::null(),
                range_bytes: u64::from(binding) + 1,
            },
        }
    }

    fn summary_resource() -> DescriptorResource {
        DescriptorResource::ReadWriteBuffer {
            buffer: vk::Buffer::null(),
            range_bytes: 4096,
        }
    }

    #[test]
    fn twin_bindings_keep_plain_writes_in_order_and_put_the_summary_buffer_last_in_its_stage_binding() {
        let plain: Vec<BindingWrite> = (0..7).map(write).collect();
        let bindings = TwinBindingWrites::new(&plain, DenoiseSummaryStage::Hot, summary_resource()).unwrap();
        let slice = bindings.as_slice();
        assert_eq!(slice.len(), 8);
        assert_eq!(&slice[..7], plain.as_slice());
        assert_eq!(
            slice[7],
            BindingWrite {
                binding: DenoiseSummaryStage::Hot.summary_binding(),
                resource: summary_resource(),
            }
        );
    }

    #[test]
    fn twin_bindings_of_the_widest_stage_fit_and_one_more_write_is_refused_with_its_stage() {
        let widest: Vec<BindingWrite> = (0..9).map(write).collect();
        let bindings = TwinBindingWrites::new(&widest, DenoiseSummaryStage::Readout, summary_resource()).unwrap();
        assert_eq!(bindings.as_slice().len(), 10);
        assert_eq!(
            bindings.as_slice()[9].binding,
            DenoiseSummaryStage::Readout.summary_binding()
        );

        let too_many: Vec<BindingWrite> = (0..MAX_TWIN_BINDING_WRITES as u32).map(write).collect();
        let error = TwinBindingWrites::new(&too_many, DenoiseSummaryStage::Spatial, summary_resource())
            .err()
            .expect("не помещается");
        assert!(matches!(
            error,
            DenoiseSummaryError::TooManyBindings {
                stage: DenoiseSummaryStage::Spatial,
                writes: 13,
                capacity: MAX_TWIN_BINDING_WRITES,
            }
        ));
    }
}
