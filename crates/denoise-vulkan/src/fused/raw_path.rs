//! Прямой RAW-путь [`super::FusedDenoiser`]: `RAW10`/`RAW16` → `CellImageDn` (`RGBA16F 0..1024`) + AWB.

use ash::vk;
use camera_contract::geometry::PixelSize;
use denoise_model::{FrameDecision, FusedSpatialMode, MemoryResetCause, NoiseThresholds};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::device_buffer::record_compute_pass_dependency;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use isp_model::params::IspParams;
use isp_model::statistics::{AwbStatistics, AwbStatisticsSettings};
use isp_vulkan::lens_shading_map::{LensShadingMapBuffer, LensShadingMapLimits};
use isp_vulkan::normalized_plane::CleanedMosaic;
use isp_vulkan::plane_meaning::{PLANE_MEANING_UNIFORM_BYTES, PlaneMeaningFacts, PlaneMeaningSlots};
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::viewfinder::front_pass::summary::FrontLevelsPlan;
use isp_vulkan::viewfinder::front_pass::summary_pipelines::FrontLevelsPassVariant;
use isp_vulkan::viewfinder::front_pass::{
    AwbTileBuffers, CheckedFrontGeometry, FRONT_PASS_UNIFORM_BYTES, check_front_params, check_front_raw_geometry,
    pack_front_uniforms_raw, pack_front_uniforms_raw_with_preview,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, LargestMosaicConfig, PreviewGridPlan, ViewfinderError, ViewfinderGeometry,
};

use super::denoise_summary::RawFrameSummaries;
use super::grid_carry::{GridChangeAction, GridPlacement, resolve_grid_change};
use super::inline_align::InlineAlignmentHook;
use super::levels_summary::RawLevelsSummary;
use super::pipelines::{self, raw_hot_binding};
use super::rollback::WrittenCellOutput;
use super::still_path::{FusedSpatialStage, ResolvedPreviewPlan, awb_layout_for_raw, resolve_preview_plan};
use super::{FusedCreateError, FusedDenoiser, FusedOutcome, fused_outcome_of, write};
use crate::frame::TemporalRefusal;

const RAW_TIMESTAMP_POINTS: [&str; 7] = [
    "fused-raw-start",
    "fused-pass1a-pack",
    "fused-pass1b-hot",
    "fused-align-inline",
    "fused-pass2-anchor",
    "fused-pass3a-temporal",
    "fused-pass3b-spatial",
];

/// Настройки прямого входа `RAW10`/`RAW16` → `CellImageDn` для [`FusedDenoiser`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FusedRawConfig {
    /// Сетка и пороги статистики AWB (совпадают с `ViewfinderIspConfig::awb_statistics`).
    pub awb_statistics: AwbStatisticsSettings,
    /// Лимиты карты виньетирования.
    pub lens_shading_map: LensShadingMapLimits,
    /// Наибольший поддерживаемый размер мозаики для проверки AWB.
    pub largest_mosaic: LargestMosaicConfig,
}

/// Вход прямого RAW-кадра для [`FusedDenoiser::record_from_raw`].
#[derive(Debug, Clone, Copy)]
pub struct FusedRawFrame<'a> {
    pub source: &'a MosaicSource,
    pub params: &'a IspParams,
    pub geometry: ViewfinderGeometry,
    pub awb_mode: FrontPassAwbMode,
    pub frame_slot: usize,
    pub stream: StreamGeneration,
    pub sequence: u64,
}

/// Итоги слота после завершения fence для [`FusedDenoiser::record_from_raw`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusedRawReport {
    pub gpu_time: TimestampCollect,
    pub awb_statistics: Option<AwbStatistics>,
}

pub(crate) struct RawState {
    pub config: FusedRawConfig,
    pub front_uniforms: Vec<HostBuffer>,
    pub meaning_slots: PlaneMeaningSlots,
    pub lens_shading_maps: Vec<LensShadingMapBuffer>,
    pub awb_buffers: AwbTileBuffers,
    pub timestamps: GpuTimestamps,
    pub awb_pending: Vec<bool>,
    /// Близнецы со сводкой уровней и её буферы; `None`, пока слой сводки не взведён (`ensure_raw_levels_summary`).
    pub levels_summary: Option<RawLevelsSummary>,
    pub last_cell_written: Option<WrittenCellOutput>,
    pub has_written_ever: bool,
    /// Где лежала сетка прошлого записанного кадра (ключ «та же ли сетка» и основа переноса памяти).
    pub last_preview_key: Option<GridPlacement>,
}

impl RawState {
    pub(crate) fn new(context: &GpuContext, cfg: FusedRawConfig, slots: usize) -> Result<Self, FusedCreateError> {
        cfg.awb_statistics
            .check_for_mosaic(PixelSize::new(cfg.largest_mosaic.width, cfg.largest_mosaic.height))
            .map_err(ViewfinderError::from)?;
        let front_uniforms = (0..slots)
            .map(|_| HostBuffer::new(context, FRONT_PASS_UNIFORM_BYTES, HostBufferUsage::UniformParameters))
            .collect::<Result<Vec<_>, _>>()?;
        let meaning_slots = PlaneMeaningSlots::new(context, slots)?;
        let lens_shading_maps = (0..slots)
            .map(|_| LensShadingMapBuffer::new(context, cfg.lens_shading_map))
            .collect::<Result<Vec<_>, _>>()?;
        let awb_buffers = AwbTileBuffers::new(context, slots, cfg.awb_statistics.grid)?;
        let timestamps = GpuTimestamps::new(context, slots, &RAW_TIMESTAMP_POINTS)?;
        Ok(Self {
            config: cfg,
            front_uniforms,
            meaning_slots,
            lens_shading_maps,
            awb_buffers,
            timestamps,
            awb_pending: vec![false; slots],
            levels_summary: None,
            last_cell_written: None,
            has_written_ever: false,
            last_preview_key: None,
        })
    }

    pub(crate) fn host_bytes(&self) -> u64 {
        self.front_uniforms.iter().map(HostBuffer::size_bytes).sum::<u64>()
            + u64::try_from(self.awb_pending.len()).unwrap_or(0) * PLANE_MEANING_UNIFORM_BYTES
    }
}

impl FusedDenoiser {
    /// Прямая запись RAW10/RAW16 → слитый шумодав → `CellImageDn` (`RGBA16F` 0..1024) + опциональный AWB
    /// в полном разрешении полезной области (`self.extent`).
    pub fn record_from_raw(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_inner(command_buffer, raw_frame, None, None, FusedSpatialStage::FullSpatial)
    }

    /// То же с опциональным встроенным проходом GPU-совмещения между Проходом 1 и Проходом 2.
    pub fn record_from_raw_with_alignment(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        inline_align: Option<InlineAlignmentHook<'_>>,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_inner(
            command_buffer,
            raw_frame,
            None,
            inline_align,
            FusedSpatialStage::FullSpatial,
        )
    }

    /// Прямая запись RAW10/RAW16 → слитый шумодав в экранной сетке [`PreviewGridPlan`] (`AreaBox` или зум `1:1`)
    /// поверх заранее выделенной ёмкости без переаллокаций GPU-памяти и без компиляции пайплайнов.
    /// Масштабирует пороги модели шума `σ² / K_eff` строго один раз внутри.
    pub fn record_preview_raw(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        preview_grid: &PreviewGridPlan,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_inner(
            command_buffer,
            raw_frame,
            Some(preview_grid),
            None,
            FusedSpatialStage::FullSpatial,
        )
    }

    /// То же для экранной сетки с опциональным встроенным проходом GPU-совмещения между Проходом 1 и Проходом 2.
    pub fn record_preview_raw_with_alignment(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        preview_grid: &PreviewGridPlan,
        inline_align: Option<InlineAlignmentHook<'_>>,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_inner(
            command_buffer,
            raw_frame,
            Some(preview_grid),
            inline_align,
            FusedSpatialStage::FullSpatial,
        )
    }

    pub(super) fn record_raw_summarized(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        preview_grid: Option<&PreviewGridPlan>,
        inline_align: Option<InlineAlignmentHook<'_>>,
        stage: FusedSpatialStage,
        summaries: RawFrameSummaries,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        let Some(raw_cfg) = self.raw.as_ref().map(|r| r.config) else {
            return Err(QualityError::InvalidConfig {
                what: "FusedDenoiser создан без raw_support".to_owned(),
            });
        };
        let slot = raw_frame.frame_slot;
        let slot_count = self.fused_uniforms.len();
        if slot >= slot_count {
            return Err(QualityError::InvalidInput {
                what: TemporalRefusal::FrameSlotOutOfRange {
                    slot,
                    slots: slot_count,
                }
                .to_string(),
            });
        }
        check_front_params(raw_frame.params).map_err(|e| QualityError::InvalidInput { what: e.to_string() })?;
        let checked_geom: CheckedFrontGeometry = check_front_raw_geometry(&raw_frame.geometry, raw_frame.source)
            .map_err(|e| QualityError::InvalidInput { what: e.to_string() })?;

        let preview = resolve_preview_plan(
            self.extent,
            self.resources.cells(),
            self.resources.static_map_active,
            raw_frame.geometry.valid_area,
            &checked_geom,
            preview_grid,
        )?;

        if raw_frame.awb_mode == FrontPassAwbMode::Compute {
            raw_cfg
                .awb_statistics
                .check_for_mosaic(preview.awb_extent)
                .map_err(|e| QualityError::InvalidInput {
                    what: format!("AWB: {e}"),
                })?;
        }
        if let Some(raw_state) = self.raw.as_ref() {
            raw_state.lens_shading_maps[slot]
                .check(&raw_frame.params.lens_shading, preview.lens_shading_size)
                .map_err(|e| QualityError::InvalidInput {
                    what: format!("lens_shading: {e}"),
                })?;
        }

        // Сводки (уровни и стадии шумодава): запросы проверяются ДО того, как шумодав заберёт факты кадра.
        let (summary_plan, denoise_grid) =
            self.plan_raw_frame_summaries(summaries, preview.active_cells, preview.sampling)?;

        let facts = match &self.pending {
            Some(f) if f.sequence.0 == raw_frame.sequence => self.pending.take(),
            None => {
                self.outcome = FusedOutcome::Refused(TemporalRefusal::FactsMissing);
                return Err(QualityError::InvalidInput {
                    what: TemporalRefusal::FactsMissing.to_string(),
                });
            }
            Some(f) => {
                let err = TemporalRefusal::FactsForAnotherFrame {
                    prepared: f.sequence.0,
                    frame: raw_frame.sequence,
                };
                self.pending = None;
                self.outcome = FusedOutcome::Refused(err.clone());
                return Err(QualityError::InvalidInput { what: err.to_string() });
            }
        }
        .ok_or_else(|| QualityError::InvalidInput {
            what: TemporalRefusal::FactsMissing.to_string(),
        })?;

        let prev_awb_pending = self.raw.as_ref().is_some_and(|r| r.awb_pending[slot]);
        let rollback = self.take_rollback(Some((slot, prev_awb_pending)));

        // Если временной слой выключен политикой/пользователем, каждый кадр идёт как одиночный (Restart),
        // а встроенное совмещение и Проход 2 полностью пропускаются без накопления памяти.
        if !self.temporal_enabled {
            self.ledger.request_reset(MemoryResetCause::ModeChanged);
        }

        // Смена кадрирования/размера сетки превью при зуме или переходе AreaBox ↔ Native1x1 меняет сетку. Если владелец
        // потока не разрешил перенос, временная память обязана сброситься до выбора шага (со снэпшотом для отката!);
        // если разрешил и перенос возможен — память переедет в новую сетку на этом кадре (`SoftRebase`).
        self.grid_carry = None;
        if let Some(raw_state) = self.raw.as_mut()
            && raw_state.last_preview_key != preview.preview_key
        {
            match resolve_grid_change(
                self.grid_change_policy,
                raw_state.last_preview_key.as_ref(),
                preview.preview_key.as_ref(),
                raw_state.has_written_ever,
            ) {
                GridChangeAction::Unchanged => {}
                GridChangeAction::RestartMemory => self.ledger.request_reset(MemoryResetCause::ModeChanged),
                GridChangeAction::Carry(carry) => self.grid_carry = Some(carry),
            }
            raw_state.last_preview_key = preview.preview_key;
        }
        // На кадре смены сетки совмещение с памятью — геометрический перенос, а не ответ модуля движения (он ещё
        // считает по прежней сетке).
        let facts = match &self.grid_carry {
            Some(carry) => carry.align_facts(facts),
            None => facts,
        };

        // Масштабируем дисперсию шума ровно один раз (при `AreaBox`: `σ² / K_eff`), не меняя `Unavailable`.
        let effective_noise = match preview.averaging_factor {
            Some(factor) => facts.noise.scaled_for_averaging(factor),
            None => facts.noise,
        };
        let ledger_facts = crate::frame::TemporalFrameFacts {
            noise: effective_noise,
            ..facts.clone()
        };
        let decision = self.ledger.decide(
            &ledger_facts.as_ledger_facts(),
            self.temporal_params.alignment_tolerance,
        );
        let effective_inline_align = if self.temporal_enabled { inline_align } else { None };

        self.begin_denoise_summary_frame(slot, denoise_grid);
        let result = self.execute_raw_frame(
            command_buffer,
            slot,
            raw_cfg,
            raw_frame,
            checked_geom,
            &preview,
            summary_plan,
            &effective_noise,
            &facts,
            &decision,
            effective_inline_align,
            stage,
        );
        self.end_denoise_summary_frame();

        match result {
            Ok(()) => {
                let reported_spatial = match stage {
                    FusedSpatialStage::RunupTemporalOnly => FusedSpatialMode::Off,
                    FusedSpatialStage::FullSpatial => self.effective_spatial_mode(&effective_noise),
                };
                self.outcome = fused_outcome_of(&decision, self.hot_enabled, reported_spatial);
                self.last_rollback = Some(rollback);
                Ok(self.current_cleaned_mosaic())
            }
            Err(error) => {
                self.discard_raw_frame_summaries_pending(slot);
                self.last_rollback = None;
                self.ledger.request_reset(MemoryResetCause::ProcessingFailed);
                self.clear_state_on_failure();
                Err(error)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "разделение RAW-подготовки и записи GPU-проходов"
    )]
    fn execute_raw_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        raw_cfg: FusedRawConfig,
        raw_frame: &FusedRawFrame<'_>,
        checked_geom: CheckedFrontGeometry,
        preview: &ResolvedPreviewPlan,
        summary_plan: FrontLevelsPlan,
        effective_noise: &NoiseThresholds,
        facts: &crate::frame::TemporalFrameFacts,
        decision: &FrameDecision,
        inline_align: Option<InlineAlignmentHook<'_>>,
        stage: FusedSpatialStage,
    ) -> Result<(), QualityError> {
        let is_restart = matches!(decision, FrameDecision::Restart(_));
        let hot_active = self.hot_enabled && !matches!(effective_noise, NoiseThresholds::Unavailable(_));
        let target = self.latest.map_or(0, |l| 1 - l);
        let latest_before = self.latest;
        let origin_px = [
            u32::try_from(preview.origin_in_valid.x).unwrap_or(0),
            u32::try_from(preview.origin_in_valid.y).unwrap_or(0),
        ];
        let (step, frame_binding) = self.resolve_step_and_uniforms(
            slot,
            preview.active_extent,
            origin_px,
            effective_noise,
            preview.static_map_active,
            facts,
            decision,
        )?;
        let spatial_mode = self.effective_spatial_mode(effective_noise);
        let cells = preview.active_cells;
        let pass1_raw_groups = self.pipelines.pass1_raw_groups(cells);
        let hot_detect_groups = self.pipelines.pass1_plane_groups(cells);
        let temporal_out_groups = self.pipelines.temporal_out_groups(cells);
        let spatial_groups = self.pipelines.spatial_groups(cells);
        let sampler = self.temporal_params.sampler;

        let front_geom = CheckedFrontGeometry {
            crop: preview.effective_crop,
            ..checked_geom
        };
        let front_bytes = match preview.front_packing {
            Some(packing) => {
                pack_front_uniforms_raw_with_preview(raw_frame.params, &front_geom, &raw_cfg.awb_statistics, packing)
            }
            None => pack_front_uniforms_raw(raw_frame.params, &front_geom, &raw_cfg.awb_statistics),
        };
        let awb_layout = awb_layout_for_raw(
            preview.sampling,
            preview.front_packing,
            raw_frame.awb_mode,
            cells,
            (
                (front_geom.crop.left - front_geom.valid_area.left) / 2,
                (front_geom.crop.top - front_geom.valid_area.top) / 2,
            ),
            (front_geom.crop.size.width / 2, front_geom.crop.size.height / 2),
            raw_cfg,
        );

        let (front_binding, meaning, awb_slot_binding) = {
            let raw_state = self.raw.as_mut().ok_or_else(|| QualityError::InvalidConfig {
                what: "нет RAW-состояния".to_owned(),
            })?;
            raw_state.front_uniforms[slot].write_bytes(0, &front_bytes)?;
            raw_state.lens_shading_maps[slot]
                .prepare(&raw_frame.params.lens_shading, preview.lens_shading_size)
                .map_err(|e| QualityError::InvalidInput {
                    what: format!("lens_shading: {e}"),
                })?;
            let shading_binding = raw_state.lens_shading_maps[slot].binding();
            let lens_extent = vk::Extent2D {
                width: preview.lens_shading_size.width,
                height: preview.lens_shading_size.height,
            };
            let meaning = raw_state.meaning_slots.prepare(
                slot,
                PlaneMeaningFacts::for_viewfinder_front_pass(raw_frame.params, lens_extent),
                shading_binding,
            )?;
            let awb_slot = raw_state
                .awb_buffers
                .slot(slot)
                .map_err(|e| QualityError::InvalidConfig { what: e.to_string() })?;
            raw_state
                .timestamps
                .record_reset(command_buffer, slot)
                .map_err(QualityError::Gpu)?;
            if raw_frame.awb_mode == FrontPassAwbMode::Compute {
                awb_slot.record_clear_for_compute(command_buffer)?;
            }
            (raw_state.front_uniforms[slot].binding(), meaning, awb_slot.binding())
        };

        let pass1_variant =
            FrontLevelsPassVariant::new(raw_frame.source, raw_frame.awb_mode, awb_layout, preview.sampling);
        self.raw_pass_pipeline(&summary_plan, pass1_variant)?
            .check_dispatch_shape(0, pass1_raw_groups)?;
        if hot_active {
            self.pipelines.hot_detect.check_dispatch_shape(0, hot_detect_groups)?;
            self.pipelines
                .hot_apply
                .check_dispatch_shape(0, pipelines::HOT_APPLY_GROUPS)?;
        }
        if !is_restart {
            self.pipelines
                .update_pipeline(sampler)?
                .check_dispatch_shape(0, self.pipelines.update_groups(cells))?;
        }
        if stage == FusedSpatialStage::FullSpatial {
            self.pipelines
                .temporal_out_pipeline(true, sampler)?
                .check_dispatch_shape(0, temporal_out_groups)?;
            if spatial_mode != FusedSpatialMode::Off {
                self.pipelines
                    .spatial_cell
                    .as_ref()
                    .and_then(|set| set.select(spatial_mode))
                    .ok_or_else(|| QualityError::InvalidConfig {
                        what: "выходные пространственные пайплайны CellImageDn не созданы".to_owned(),
                    })?
                    .check_dispatch_shape(0, spatial_groups)?;
            }
        }

        if let Some(raw_state) = self.raw.as_mut() {
            raw_state
                .timestamps
                .record_point(command_buffer, slot, 0, TimestampStage::AllCommandsDone)
                .map_err(QualityError::Gpu)?;
        }
        record_compute_pass_dependency(&self.context, command_buffer);

        // Все выходные storage-дескрипторы Прохода 1a переводим в GENERAL до bind/dispatch.
        self.resources
            .current_flags
            .record_prepare_for_compute_write(command_buffer, self.resources.current_flags_prev_use);
        self.resources
            .current_dn
            .record_prepare_for_compute_write(command_buffer, self.resources.current_dn_prev_use);
        let pair = &self.resources.pairs[target];
        pair.values_dn
            .record_prepare_for_compute_write(command_buffer, pair.values_prev_use);
        pair.counts
            .record_prepare_for_compute_write(command_buffer, pair.counts_prev_use);

        let mut pass1_writes = vec![
            write(raw_hot_binding::SOURCE, raw_frame.source.compute_binding()),
            write(raw_hot_binding::FRONT_PARAMS, front_binding),
            write(
                raw_hot_binding::CURRENT_DN_OUT,
                self.resources.current_dn.storage_binding(),
            ),
            write(
                raw_hot_binding::CURRENT_FLAGS_OUT,
                self.resources.current_flags.storage_binding(),
            ),
            write(raw_hot_binding::MEMORY_OUT, pair.values_dn.storage_binding()),
            write(raw_hot_binding::COUNT_OUT, pair.counts.storage_binding()),
            write(raw_hot_binding::FRAME, frame_binding),
            write(raw_hot_binding::LENS_SHADING, meaning.bindings().lens_shading_map()),
        ];
        if raw_frame.awb_mode == FrontPassAwbMode::Compute {
            pass1_writes.push(write(raw_hot_binding::AWB_TILES, awb_slot_binding));
        }
        self.push_raw_levels_summary_binding(&summary_plan, pass1_variant, slot, &mut pass1_writes)?;
        self.record_raw_pass1_dispatch(
            command_buffer,
            slot,
            &summary_plan,
            pass1_variant,
            &pass1_writes,
            pass1_raw_groups,
        )?;
        if let Some(raw_state) = self.raw.as_mut() {
            raw_state
                .timestamps
                .record_point(command_buffer, slot, 1, TimestampStage::ComputeShaderDone)
                .map_err(QualityError::Gpu)?;
        }

        self.record_pass1_hot_pixels(
            command_buffer,
            slot,
            cells,
            is_restart,
            hot_active,
            target,
            frame_binding,
            meaning.bindings(),
        )?;

        if let Some(raw_state) = self.raw.as_mut() {
            raw_state
                .timestamps
                .record_point(command_buffer, slot, 2, TimestampStage::ComputeShaderDone)
                .map_err(QualityError::Gpu)?;
        }

        self.run_inline_alignment_stage(command_buffer, slot, is_restart, target, cells, inline_align)?;
        if let Some(raw_state) = self.raw.as_mut() {
            raw_state
                .timestamps
                .record_point(command_buffer, slot, 3, TimestampStage::ComputeShaderDone)
                .map_err(QualityError::Gpu)?;
        }

        let cell_out_binding = self
            .resources
            .cell_output
            .as_ref()
            .ok_or_else(|| QualityError::InvalidConfig {
                what: "CellImageDn не выделен".to_owned(),
            })?
            .storage_binding();

        self.record_pass2(
            command_buffer,
            slot,
            Self::pass2_args(cells, is_restart, target, latest_before, frame_binding),
        )?;
        if let Some(raw_state) = self.raw.as_mut() {
            raw_state
                .timestamps
                .record_point(command_buffer, slot, 4, TimestampStage::ComputeShaderDone)
                .map_err(QualityError::Gpu)?;
        }

        if stage == FusedSpatialStage::FullSpatial {
            self.record_pass3a(
                command_buffer,
                slot,
                cells,
                is_restart,
                target,
                frame_binding,
                meaning.bindings(),
                spatial_mode,
                cell_out_binding,
                true,
            )?;
            if let Some(raw_state) = self.raw.as_mut() {
                raw_state
                    .timestamps
                    .record_point(command_buffer, slot, 5, TimestampStage::ComputeShaderDone)
                    .map_err(QualityError::Gpu)?;
            }

            self.record_pass3b(
                command_buffer,
                slot,
                cells,
                is_restart,
                step,
                target,
                frame_binding,
                meaning.bindings(),
                spatial_mode,
                cell_out_binding,
                true,
            )?;
            if let Some(raw_state) = self.raw.as_mut() {
                raw_state
                    .timestamps
                    .record_point(command_buffer, slot, 6, TimestampStage::ComputeShaderDone)
                    .map_err(QualityError::Gpu)?;
            }
        } else {
            // При RunupTemporalOnly Проходы 3a/3b не запускались — закрываем метки 5/6 и обновляем active ping-pong.
            if let Some(raw_state) = self.raw.as_mut() {
                raw_state
                    .timestamps
                    .record_point(command_buffer, slot, 5, TimestampStage::ComputeShaderDone)
                    .map_err(QualityError::Gpu)?;
                raw_state
                    .timestamps
                    .record_point(command_buffer, slot, 6, TimestampStage::ComputeShaderDone)
                    .map_err(QualityError::Gpu)?;
            }
            self.latest = Some(target);
            self.last_was_restart = is_restart;
            self.last_step = step;
        }

        if let Some(raw_state) = self.raw.as_mut() {
            if raw_frame.awb_mode == FrontPassAwbMode::Compute {
                raw_state
                    .awb_buffers
                    .slot(slot)
                    .map_err(|e| QualityError::InvalidConfig { what: e.to_string() })?
                    .record_compute_write_to_host_read(command_buffer);
            }
            raw_state.awb_pending[slot] = raw_frame.awb_mode == FrontPassAwbMode::Compute;
            if stage == FusedSpatialStage::FullSpatial {
                raw_state.last_cell_written = Some(WrittenCellOutput {
                    stream: raw_frame.stream,
                    sequence: raw_frame.sequence,
                    active_extent: preview.active_extent,
                    origin_in_valid_area: preview.origin_in_valid,
                    plane_mapping: preview.plane_mapping,
                });
                raw_state.has_written_ever = true;
            } else {
                raw_state.last_cell_written = None;
            }
        }
        Ok(())
    }

    /// Собирает тайминги и статистику AWB после завершения fence слота для `record_from_raw` и `record_preview_raw`.
    pub fn collect_raw_slot(&mut self, frame_slot: usize) -> Result<FusedRawReport, QualityError> {
        self.pipelines.release_slot_after_fence(frame_slot)?;
        self.release_raw_frame_summary_slots_after_fence(frame_slot)?;
        let raw_state = self.raw.as_mut().ok_or_else(|| QualityError::InvalidConfig {
            what: "FusedDenoiser создан без raw_support".to_owned(),
        })?;
        let gpu_time = raw_state
            .timestamps
            .try_collect(frame_slot)
            .map_err(QualityError::Gpu)?;
        let awb_statistics = if *raw_state.awb_pending.get(frame_slot).unwrap_or(&false) {
            raw_state.awb_pending[frame_slot] = false;
            Some(
                raw_state
                    .awb_buffers
                    .read(frame_slot)
                    .map_err(|e| QualityError::InvalidConfig { what: e.to_string() })?,
            )
        } else {
            None
        };
        Ok(FusedRawReport {
            gpu_time,
            awb_statistics,
        })
    }
}
