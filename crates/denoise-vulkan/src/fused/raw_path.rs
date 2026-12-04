//! Прямой RAW-путь [`super::FusedDenoiser`]: `RAW10`/`RAW16` → `CellImageDn` (`RGBA16F 0..1024`) + AWB.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize};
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
use isp_vulkan::viewfinder::front_pass::{
    AwbTileBuffers, CheckedFrontGeometry, FRONT_PASS_UNIFORM_BYTES, FrontPassAwbShape, FrontPreviewPacking,
    check_front_params, check_front_raw_geometry, pack_front_uniforms_raw, pack_front_uniforms_raw_with_preview,
};
use isp_vulkan::viewfinder::{
    AwbGroupLayout, FrontPassAwbMode, LargestMosaicConfig, PreviewGridPlan, PreviewSamplingMode, ViewfinderError,
    ViewfinderGeometry,
};
use noise_model::SampleAveragingFactor;

use super::inline_align::InlineAlignmentHook;
use super::pipelines::{self, raw_hot_binding};
use super::rollback::WrittenCellOutput;
use super::{FusedCreateError, FusedDenoiser, FusedOutcome, fused_outcome_of, write};
use crate::frame::TemporalRefusal;

const RAW_TIMESTAMP_POINTS: [&str; 5] = [
    "fused-raw-start",
    "fused-pass1",
    "fused-pass2",
    "fused-pass3a",
    "fused-pass3b",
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
    pub last_cell_written: Option<WrittenCellOutput>,
    pub has_written_ever: bool,
    pub last_preview_key: Option<(PixelRect, vk::Extent2D)>,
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

struct ResolvedPreviewPlan {
    sampling: PreviewSamplingMode,
    active_cells: (u32, u32),
    active_extent: vk::Extent2D,
    origin_in_valid: vk::Offset2D,
    lens_shading_size: PixelSize,
    front_packing: Option<FrontPreviewPacking>,
    awb_extent: PixelSize,
    preview_key: Option<(PixelRect, vk::Extent2D)>,
    averaging_factor: Option<SampleAveragingFactor>,
    static_map_active: bool,
}

impl FusedDenoiser {
    /// Прямая запись RAW10/RAW16 → слитый шумодав → `CellImageDn` (`RGBA16F` 0..1024) + опциональный AWB
    /// в полном разрешении полезной области (`self.extent`).
    pub fn record_from_raw(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_inner(command_buffer, raw_frame, None, None)
    }

    /// То же с опциональным встроенным проходом GPU-совмещения между Проходом 1 и Проходом 2.
    pub fn record_from_raw_with_alignment(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        inline_align: Option<InlineAlignmentHook<'_>>,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_inner(command_buffer, raw_frame, None, inline_align)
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
        self.record_raw_inner(command_buffer, raw_frame, Some(preview_grid), None)
    }

    /// То же для экранной сетки с опциональным встроенным проходом GPU-совмещения между Проходом 1 и Проходом 2.
    pub fn record_preview_raw_with_alignment(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        preview_grid: &PreviewGridPlan,
        inline_align: Option<InlineAlignmentHook<'_>>,
    ) -> Result<CleanedMosaic<'_>, QualityError> {
        self.record_raw_inner(command_buffer, raw_frame, Some(preview_grid), inline_align)
    }

    fn record_raw_inner(
        &mut self,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        preview_grid: Option<&PreviewGridPlan>,
        inline_align: Option<InlineAlignmentHook<'_>>,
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

        let capacity_cells = self.resources.cells();
        let preview = match preview_grid {
            None => {
                if checked_geom.valid_extent != self.extent {
                    return Err(QualityError::InvalidInput {
                        what: TemporalRefusal::ExtentMismatch {
                            expected: (self.extent.width, self.extent.height),
                            actual: (checked_geom.valid_extent.width, checked_geom.valid_extent.height),
                        }
                        .to_string(),
                    });
                }
                ResolvedPreviewPlan {
                    sampling: PreviewSamplingMode::Native1x1,
                    active_cells: capacity_cells,
                    active_extent: self.extent,
                    origin_in_valid: vk::Offset2D { x: 0, y: 0 },
                    lens_shading_size: checked_geom.valid_area.size,
                    front_packing: None,
                    awb_extent: checked_geom.crop.size,
                    preview_key: None,
                    averaging_factor: None,
                    static_map_active: self.resources.static_map_active,
                }
            }
            Some(grid) => {
                if grid.source_crop != checked_geom.crop {
                    return Err(QualityError::InvalidInput {
                        what: format!(
                            "кадрирование сетки превью {:?} не совпадает с геометрией кадра {:?}",
                            grid.source_crop, checked_geom.crop
                        ),
                    });
                }
                if grid.output_cells.width == 0
                    || grid.output_cells.height == 0
                    || grid.output_cells.width > capacity_cells.0
                    || grid.output_cells.height > capacity_cells.1
                {
                    return Err(QualityError::InvalidInput {
                        what: format!(
                            "размер сетки превью {}x{} превышает ёмкость шумодава {}x{}",
                            grid.output_cells.width, grid.output_cells.height, capacity_cells.0, capacity_cells.1
                        ),
                    });
                }
                let active_extent = vk::Extent2D {
                    width: grid.output_cells.width * 2,
                    height: grid.output_cells.height * 2,
                };
                let packing = FrontPreviewPacking::from_plan(grid, raw_frame.geometry.valid_area);
                let awb_extent = if packing.offset_cells == (0, 0) && grid.sampling == PreviewSamplingMode::Native1x1 {
                    checked_geom.crop.size
                } else {
                    PixelSize::new(active_extent.width, active_extent.height)
                };
                let averaging_factor = if grid.noise_averaging_factor > 1.0 {
                    Some(SampleAveragingFactor::new(grid.noise_averaging_factor).map_err(|e| {
                        QualityError::InvalidInput {
                            what: format!("коэффициент усреднения сетки превью: {e}"),
                        }
                    })?)
                } else {
                    None
                };
                // Статическая карта дефектов 12 Мп привязана к координатам полного сенсора 1:1.
                let static_map_active = self.resources.static_map_active
                    && matches!(grid.sampling, PreviewSamplingMode::Native1x1)
                    && grid.cell_image_origin_in_valid == vk::Offset2D { x: 0, y: 0 };
                ResolvedPreviewPlan {
                    sampling: grid.sampling,
                    active_cells: (grid.output_cells.width, grid.output_cells.height),
                    active_extent,
                    origin_in_valid: grid.cell_image_origin_in_valid,
                    lens_shading_size: grid.isp_geometry.valid_area.size,
                    front_packing: Some(packing),
                    awb_extent,
                    preview_key: Some((grid.source_crop, grid.output_cells)),
                    averaging_factor,
                    static_map_active,
                }
            }
        };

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

        // Смена кадрирования/размера сетки превью при зуме или переходе AreaBox ↔ Native1x1 меняет сетку,
        // поэтому временная память обязана сброситься до выбора шага (со снэпшотом для отката!).
        if let Some(raw_state) = self.raw.as_mut()
            && raw_state.last_preview_key != preview.preview_key
        {
            if raw_state.has_written_ever {
                self.ledger.request_reset(MemoryResetCause::ModeChanged);
            }
            raw_state.last_preview_key = preview.preview_key;
        }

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

        let result = self.execute_raw_frame(
            command_buffer,
            slot,
            raw_cfg,
            raw_frame,
            checked_geom,
            &preview,
            &effective_noise,
            &facts,
            &decision,
            inline_align,
        );

        match result {
            Ok(()) => {
                self.outcome = fused_outcome_of(
                    &decision,
                    self.hot_enabled,
                    self.effective_spatial_mode(&effective_noise),
                );
                self.last_rollback = Some(rollback);
                Ok(self.current_cleaned_mosaic())
            }
            Err(error) => {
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
        effective_noise: &NoiseThresholds,
        facts: &crate::frame::TemporalFrameFacts,
        decision: &FrameDecision,
        inline_align: Option<InlineAlignmentHook<'_>>,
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

        let front_bytes = match preview.front_packing {
            Some(packing) => {
                pack_front_uniforms_raw_with_preview(raw_frame.params, &checked_geom, &raw_cfg.awb_statistics, packing)
            }
            None => pack_front_uniforms_raw(raw_frame.params, &checked_geom, &raw_cfg.awb_statistics),
        };
        let awb_layout = if raw_frame.awb_mode == FrontPassAwbMode::Skip {
            AwbGroupLayout::General
        } else if matches!(preview.sampling, PreviewSamplingMode::AreaBox { .. }) {
            FrontPassAwbShape {
                valid_cells: cells,
                crop_offset_cells: (0, 0),
                crop_cells: cells,
                group: (pipelines::PASS1_RAW_WG_X, pipelines::PASS1_RAW_WG_Y),
                grid: raw_cfg.awb_statistics.grid,
            }
            .group_layout()
        } else {
            FrontPassAwbShape {
                valid_cells: (
                    checked_geom.valid_extent.width / 2,
                    checked_geom.valid_extent.height / 2,
                ),
                crop_offset_cells: (
                    (checked_geom.crop.left - checked_geom.valid_area.left) / 2,
                    (checked_geom.crop.top - checked_geom.valid_area.top) / 2,
                ),
                crop_cells: (checked_geom.crop.size.width / 2, checked_geom.crop.size.height / 2),
                group: (pipelines::PASS1_RAW_WG_X, pipelines::PASS1_RAW_WG_Y),
                grid: raw_cfg.awb_statistics.grid,
            }
            .group_layout()
        };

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

        self.pipelines
            .raw_hot_pack
            .as_ref()
            .ok_or_else(|| QualityError::InvalidConfig {
                what: "RAW-пайплайны не созданы".to_owned(),
            })?
            .select(preview.sampling, raw_frame.source, raw_frame.awb_mode, awb_layout)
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
        let raw_pipe = self
            .pipelines
            .raw_hot_pack
            .as_mut()
            .ok_or_else(|| QualityError::InvalidConfig {
                what: "RAW-пайплайны не созданы".to_owned(),
            })?
            .select_mut(preview.sampling, raw_frame.source, raw_frame.awb_mode, awb_layout);
        raw_pipe.bind(slot, &pass1_writes)?;
        raw_pipe.record_dispatch(command_buffer, slot, &[], pass1_raw_groups)?;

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
                .record_point(command_buffer, slot, 1, TimestampStage::ComputeShaderDone)
                .map_err(QualityError::Gpu)?;
        }

        self.run_inline_alignment_stage(command_buffer, slot, is_restart, target, cells, inline_align)?;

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
                .record_point(command_buffer, slot, 2, TimestampStage::ComputeShaderDone)
                .map_err(QualityError::Gpu)?;
        }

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
                .record_point(command_buffer, slot, 3, TimestampStage::ComputeShaderDone)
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
                .record_point(command_buffer, slot, 4, TimestampStage::ComputeShaderDone)
                .map_err(QualityError::Gpu)?;
            if raw_frame.awb_mode == FrontPassAwbMode::Compute {
                raw_state
                    .awb_buffers
                    .slot(slot)
                    .map_err(|e| QualityError::InvalidConfig { what: e.to_string() })?
                    .record_compute_write_to_host_read(command_buffer);
            }
            raw_state.awb_pending[slot] = raw_frame.awb_mode == FrontPassAwbMode::Compute;
            raw_state.last_cell_written = Some(WrittenCellOutput {
                stream: raw_frame.stream,
                sequence: raw_frame.sequence,
                active_extent: preview.active_extent,
                origin_in_valid_area: preview.origin_in_valid,
            });
            raw_state.has_written_ever = true;
        }
        Ok(())
    }

    /// Собирает тайминги и статистику AWB после завершения fence слота для `record_from_raw` и `record_preview_raw`.
    pub fn collect_raw_slot(&mut self, frame_slot: usize) -> Result<FusedRawReport, QualityError> {
        self.pipelines.release_slot_after_fence(frame_slot)?;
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
