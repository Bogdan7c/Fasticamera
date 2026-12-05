//! Работы группы `denoise_profile` (сессия `10a`): детальное профилирование каждого прохода
//! `FusedDenoiser` (`1a`, `1b`, `p2`, `p3a`, `p3b`) и `InlineAlignmentSession` (`apyr`, `adwn`, `ahst`, `alk`, `aslv`)
//! на экранной сетке `1440×1080` (`AreaBox`).

use std::time::Duration;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop};
use camera_motion::TargetToReference;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::SpatialParams;
use denoise_model::{FusedSpatialMode, HistorySampler, MemoryResetCause, NoiseCheckParams};
use denoise_vulkan::{
    FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile, FusedRawConfig, FusedRawFrame, InlineAlignPatch,
    InlineAlignmentStage,
};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_bytes, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::saturation::{
    DigestPart, Fnv1a64, FrameRecording, OutputPixels, PassTimeLog, PassTimeSummary, SaturationWorkload, SlotId,
    WorkloadDigest,
};
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatistics;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::saturation::{
    DEFAULT_DIGEST_FRAMES, GpuMemoryReport, PASS_LOG_CAPACITY_FRAMES, PlaneShift, RawFrameHolder, SequenceConfig,
    ViewfinderCounters, ViewfinderSaturationConfig, synthesize_sequence, synthetic_raw10_holder,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, IspStage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderGeometry, ViewfinderIsp,
};
use motion_vulkan::{InlineAlignRequest, InlineAlignStatus, InlineAlignmentSession, InlineAnchorMode};

use super::fused_work::{
    CleanedIspArgs, DIGEST_STREAM, FailureSlot, WARMUP_SLOT, WINDOW_STREAM, build_err, find_span_duration,
    isp_output_digest, isp_output_pixels, push_viewfinder_image_memory, record_isp_cleaned, sequence_facts_for,
};
use super::screen_preview_work::{SplitScreenPreviewWork, resolve_screen_preview_plan, scale_facts_for_preview};
use super::{BenchWork, BuildError, GpuWorkloadExecutor, PipelineKind, SceneOverride, staged_work, viewfinder_variant};
use crate::saturation_bench::catalog::{
    BenchHotPixels, BenchInlineAlignment, DenoiseProfileGrid, DenoiseProfileVariant, ViewfinderVariant,
};
use crate::saturation_bench::extras::WorkloadExtras;
use crate::saturation_bench::temporal_stage::adapter::{HISTORY_COUNTS_PART_LABEL, HISTORY_VALUES_PART_LABEL};
use crate::saturation_bench::temporal_stage::facts::temporal_facts;

/// Компактные имена проходов для детального профилирования `denoise_profile`.
const PROFILE_PASS_LABELS: [&str; 11] = [
    "1a", "1b", "apyr", "adwn", "ahst", "alk", "aslv", "p2", "p3a", "p3b", "isp",
];

/// Реалистичное возмущение гиро-подсказки (preview px), чтобы `tile_align_lk` реально выполнял итерации уточнения.
const SEED_PERTURBATION_PX: (f64, f64) = (1.5, -1.0);

struct DenoiseProfileWork {
    grid: DenoiseProfileGrid,
    isp: ViewfinderIsp,
    denoiser: FusedDenoiser,
    align_session: Option<InlineAlignmentSession>,
    params: IspParams,
    full_geometry: ViewfinderGeometry,
    plan: PreviewGridPlan,
    config: ViewfinderSaturationConfig,
    sequence: SequenceConfig,
    sources: Vec<MosaicSource>,
    _holders: Vec<Box<dyn RawFrameHolder>>,
    raw_gpu_bytes: u64,
    context: GpuContext,
    times: PassTimeLog,
    counters: ViewfinderCounters,
    last_awb: Option<AwbStatistics>,
    pipelines_created_before_run: u64,
    alignment_tolerance_px: f64,
    anchor_shift_preview: PlaneShift,
    slot_used_solver: Vec<bool>,
    failure: FailureSlot,
}

fn resolve_profile_grid(
    config: &mut ViewfinderSaturationConfig,
    grid: DenoiseProfileGrid,
) -> Result<(ViewfinderGeometry, PreviewGridPlan), String> {
    let logical_display = match grid {
        DenoiseProfileGrid::Screen1440x1080 => return resolve_screen_preview_plan(config),
        DenoiseProfileGrid::Video1080p => vk::Extent2D {
            width: 540,
            height: 960,
        },
        DenoiseProfileGrid::Video4k => vk::Extent2D {
            width: 2160,
            height: 3840,
        },
    };
    config.crop = ViewfinderCrop {
        aspect: CropAspect::LongToShort { long: 16, short: 9 },
        ..config.crop
    };
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: config.frame_size,
    };
    let full_geometry = ViewfinderGeometry::from_crop(valid_area, &config.crop, config.sensor_orientation)
        .map_err(|e| e.to_string())?;
    let plan = PreviewGridPlan::resolve(
        valid_area,
        &config.crop,
        config.sensor_orientation,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: logical_display,
        },
    )
    .map_err(|e| e.to_string())?;
    Ok((full_geometry, plan))
}

impl DenoiseProfileWork {
    #[expect(clippy::too_many_arguments, reason = "сборка профильной/видео работы по сетке")]
    fn new(
        context: &GpuContext,
        mut config: ViewfinderSaturationConfig,
        params: IspParams,
        sequence: SequenceConfig,
        grid: DenoiseProfileGrid,
        spatial_mode: FusedSpatialMode,
        align: BenchInlineAlignment,
        hot_pixels: BenchHotPixels,
    ) -> Result<Self, String> {
        config.validate().map_err(|e| e.to_string())?;
        sequence.validate().map_err(|e| e.to_string())?;
        let raw_frames = synthesize_sequence(&sequence, config.frame_size, config.raw10_row_padding_bytes)
            .map_err(|e| e.to_string())?;
        let raw_gpu_bytes = raw_frames.iter().map(|f| f.bytes.len() as u64).sum();
        let holders = raw_frames
            .iter()
            .map(|f| synthetic_raw10_holder(context, f))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let sources = holders.iter().map(|h| h.source()).collect();
        let (full_geometry, plan) = resolve_profile_grid(&mut config, grid)?;
        let capacity_extent = vk::Extent2D {
            width: plan.capacity_cells.width * 2,
            height: plan.capacity_cells.height * 2,
        };
        let temporal_params = super::super::fused_stage::adapter::bench_temporal_params(HistorySampler::CatmullRom)?;
        let alignment_tolerance_px = temporal_params.alignment_tolerance.pixels();
        let denoiser = FusedDenoiser::new(
            context,
            &FusedDenoiserConfig {
                extent: capacity_extent,
                frame_slots: config.isp.frame_slots,
                hot_enabled: hot_pixels == BenchHotPixels::Enabled,
                hot_params: HotPixelParams::default(),
                static_defect_map: None,
                temporal_knobs: NoiseCheckParams::default(),
                temporal_params,
                spatial_mode,
                spatial_params: SpatialParams::default(),
                raw_support: Some(FusedRawConfig {
                    awb_statistics: config.isp.awb_statistics,
                    lens_shading_map: config.isp.lens_shading_map,
                    largest_mosaic: config.isp.largest_mosaic,
                }),
                pipeline_profile: FusedPipelineProfile::ViewfinderRaw,
            },
        )
        .map_err(|e| e.to_string())?;
        let align_session = match align {
            BenchInlineAlignment::On => {
                Some(InlineAlignmentSession::new(context, config.isp.frame_slots).map_err(|e| e.to_string())?)
            }
            BenchInlineAlignment::Off => None,
        };
        let slots = config.isp.frame_slots;
        let mut work = Self {
            grid,
            isp: ViewfinderIsp::new(context, &config.isp).map_err(|e| e.to_string())?,
            denoiser,
            align_session,
            params,
            full_geometry,
            plan,
            config,
            sequence,
            sources,
            _holders: holders,
            raw_gpu_bytes,
            context: context.clone(),
            times: PassTimeLog::new(&PROFILE_PASS_LABELS, PASS_LOG_CAPACITY_FRAMES),
            counters: ViewfinderCounters::default(),
            last_awb: None,
            pipelines_created_before_run: 0,
            alignment_tolerance_px,
            anchor_shift_preview: PlaneShift::ZERO,
            slot_used_solver: vec![false; slots],
            failure: FailureSlot::default(),
        };
        work.warm_up()?;
        work.reset_state();
        work.pipelines_created_before_run = work.isp.variant_stats().created_in_frame;
        Ok(work)
    }

    fn reset_state(&mut self) {
        self.denoiser.reset(MemoryResetCause::Explicit);
        if let Some(session) = &mut self.align_session {
            session.clear_anchor();
        }
        self.anchor_shift_preview = PlaneShift::ZERO;
        self.slot_used_solver.fill(false);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "общая запись кадра профиля с опциональным inline-совмещением"
    )]
    fn record_with_optional_align<'a>(
        grid: DenoiseProfileGrid,
        denoiser: &'a mut FusedDenoiser,
        align_session: &mut Option<InlineAlignmentSession>,
        anchor_shift_preview: &mut PlaneShift,
        slot_used_solver: &mut [bool],
        alignment_tolerance_px: f64,
        command_buffer: vk::CommandBuffer,
        raw_frame: &FusedRawFrame<'_>,
        plan: &PreviewGridPlan,
        cur_shift_preview: PlaneShift,
    ) -> Result<isp_vulkan::normalized_plane::CleanedMosaic<'a>, String> {
        let slot = raw_frame.frame_slot;
        let use_sliding = !matches!(grid, DenoiseProfileGrid::Screen1440x1080);
        if let Some(session) = align_session.as_mut() {
            let mut hook = |stage: &InlineAlignmentStage| {
                let mosaic_extent = PixelSize::new(stage.active_cells.width * 2, stage.active_cells.height * 2);
                if stage.is_restart {
                    *anchor_shift_preview = cur_shift_preview;
                    slot_used_solver[slot] = false;
                    let res = if use_sliding {
                        session.record_anchor_with_exposure(
                            stage.command_buffer,
                            stage.frame_slot,
                            mosaic_extent,
                            stage.packed_cell_dn,
                            1.0,
                        )
                    } else {
                        session.record_anchor(
                            stage.command_buffer,
                            stage.frame_slot,
                            mosaic_extent,
                            stage.packed_cell_dn,
                        )
                    };
                    res.map_err(|e| isp_vulkan::quality::QualityError::InvalidConfig { what: e.to_string() })?;
                    return Ok(InlineAlignPatch::Unchanged);
                }
                let true_shift = PlaneShift {
                    dx: cur_shift_preview.dx - anchor_shift_preview.dx,
                    dy: cur_shift_preview.dy - anchor_shift_preview.dy,
                };
                let seed_preview = TargetToReference::translation(
                    f64::from(true_shift.dx) + SEED_PERTURBATION_PX.0,
                    f64::from(true_shift.dy) + SEED_PERTURBATION_PX.1,
                );
                let promote_kf = use_sliding && raw_frame.sequence > 0 && raw_frame.sequence.is_multiple_of(45);
                let anchor_mode = if use_sliding {
                    InlineAnchorMode::GpuSlidingKeyframe {
                        promote_kf_candidate: promote_kf,
                        rebase_corner_drift_px: 64.0,
                        cur_exposure_product: 1.0,
                    }
                } else {
                    InlineAnchorMode::LegacyCpuOrigin
                };
                let patched = session
                    .record_align_and_patch(
                        stage.command_buffer,
                        stage.frame_slot,
                        &InlineAlignRequest {
                            mosaic_extent,
                            seed_preview,
                            eval_point_preview: (
                                f64::from(stage.active_cells.width),
                                f64::from(stage.active_cells.height),
                            ),
                            alignment_tolerance_px,
                            gyro_fallback_allowed: false,
                            anchor_origin_cells: stage.anchor_origin_cells,
                            packed_cell_dn: stage.packed_cell_dn,
                            fused_frame_storage: stage.fused_frame_storage,
                            patch_fused_enabled: true,
                            anchor_mode,
                        },
                    )
                    .map_err(|e| isp_vulkan::quality::QualityError::InvalidConfig { what: e.to_string() })?;
                if promote_kf {
                    *anchor_shift_preview = cur_shift_preview;
                }
                slot_used_solver[slot] = patched;
                Ok(if patched {
                    InlineAlignPatch::PatchedFusedFrame
                } else {
                    InlineAlignPatch::Unchanged
                })
            };
            denoiser
                .record_preview_raw_with_alignment(command_buffer, raw_frame, plan, Some(&mut hook))
                .map_err(|e| e.to_string())
        } else {
            slot_used_solver[slot] = false;
            denoiser
                .record_preview_raw(command_buffer, raw_frame, plan)
                .map_err(|e| e.to_string())
        }
    }

    fn run_blocking_frame(
        &mut self,
        frame_index: u64,
        stream: StreamGeneration,
        awb_mode: FrontPassAwbMode,
    ) -> Result<(), String> {
        let seq_facts = scale_facts_for_preview(sequence_facts_for(&self.sequence, frame_index, stream), &self.plan);
        let cur_shift_preview = seq_facts.to_sequence_start;
        let temporal = temporal_facts(&seq_facts).map_err(|e| e.to_string())?;
        self.denoiser.prepare_frame(&temporal);
        let source = self.sources[(frame_index % self.sources.len() as u64) as usize];
        let mut inner_err: Option<String> = None;
        run_one_shot_blocking(&self.context, |cmd| {
            source.record_acquire_for(&self.context, cmd, ConsumerStage::Compute);
            let res = Self::record_with_optional_align(
                self.grid,
                &mut self.denoiser,
                &mut self.align_session,
                &mut self.anchor_shift_preview,
                &mut self.slot_used_solver,
                self.alignment_tolerance_px,
                cmd,
                &FusedRawFrame {
                    source: &source,
                    params: &self.params,
                    geometry: self.full_geometry,
                    awb_mode,
                    frame_slot: WARMUP_SLOT,
                    stream,
                    sequence: frame_index,
                },
                &self.plan,
                cur_shift_preview,
            )
            .and_then(|mosaic| {
                record_isp_cleaned(
                    &mut self.isp,
                    cmd,
                    CleanedIspArgs {
                        mosaic,
                        stream,
                        params: &self.params,
                        geometry: self.plan.isp_geometry,
                        config: &self.config,
                        frame_index,
                        slot: WARMUP_SLOT,
                    },
                )
            });
            source.record_release_for(&self.context, cmd, ConsumerStage::Compute);
            if let Err(err) = res {
                inner_err = Some(err.clone());
                return Err(GpuError::InvalidState { what: err });
            }
            Ok(())
        })
        .map_err(|e| inner_err.unwrap_or_else(|| e.to_string()))?;
        let raw_report = self.denoiser.collect_raw_slot(WARMUP_SLOT).map_err(|e| e.to_string())?;
        if let Some(session) = &mut self.align_session {
            let align_report = session.collect_slot(WARMUP_SLOT).map_err(|e| e.to_string())?;
            if self.slot_used_solver[WARMUP_SLOT]
                && let Some(solver) = align_report.solver
                && solver.status != InlineAlignStatus::AppliedImageFit
            {
                return Err(format!("inline alignment не сошёлся на прогреве/отпечатке: {solver:?}"));
            }
        }
        self.isp.collect(WARMUP_SLOT).map_err(|e| e.to_string())?;
        if let Some(stats) = raw_report.awb_statistics {
            self.last_awb = Some(stats);
        }
        Ok(())
    }

    fn warm_up(&mut self) -> Result<(), String> {
        self.run_blocking_frame(0, WINDOW_STREAM, FrontPassAwbMode::Compute)?;
        let second_mode = if self.config.awb_statistics_every_n_frames > 1 {
            FrontPassAwbMode::Skip
        } else {
            FrontPassAwbMode::Compute
        };
        self.run_blocking_frame(1, WINDOW_STREAM, second_mode)?;
        self.last_awb = None;
        Ok(())
    }
}

impl SaturationWorkload for DenoiseProfileWork {
    fn record_frame(&mut self, recording: FrameRecording) -> Result<(), GpuError> {
        let slot = recording.slot().index();
        let slots = self.isp.frame_slots();
        if slot >= slots {
            return Err(self.failure.note(format!("слот {slot} >= {slots}")));
        }
        let frame_index = recording.frame_index();
        let seq_facts = scale_facts_for_preview(
            sequence_facts_for(&self.sequence, frame_index, WINDOW_STREAM),
            &self.plan,
        );
        let cur_shift_preview = seq_facts.to_sequence_start;
        let temporal = match temporal_facts(&seq_facts) {
            Ok(t) => t,
            Err(e) => return Err(self.failure.note(e.to_string())),
        };
        self.denoiser.prepare_frame(&temporal);

        let statistics_due =
            self.config.stages.contains(IspStage::AwbStatistics) && self.config.statistics_due(frame_index);
        let awb_mode = if statistics_due {
            FrontPassAwbMode::Compute
        } else {
            FrontPassAwbMode::Skip
        };
        let source = self.sources[(frame_index % self.sources.len() as u64) as usize];
        let cmd = recording.command_buffer();
        source.record_acquire_for(&self.context, cmd, ConsumerStage::Compute);
        let res = Self::record_with_optional_align(
            self.grid,
            &mut self.denoiser,
            &mut self.align_session,
            &mut self.anchor_shift_preview,
            &mut self.slot_used_solver,
            self.alignment_tolerance_px,
            cmd,
            &FusedRawFrame {
                source: &source,
                params: &self.params,
                geometry: self.full_geometry,
                awb_mode,
                frame_slot: slot,
                stream: WINDOW_STREAM,
                sequence: frame_index,
            },
            &self.plan,
            cur_shift_preview,
        )
        .and_then(|mosaic| {
            record_isp_cleaned(
                &mut self.isp,
                cmd,
                CleanedIspArgs {
                    mosaic,
                    stream: WINDOW_STREAM,
                    params: &self.params,
                    geometry: self.plan.isp_geometry,
                    config: &self.config,
                    frame_index,
                    slot,
                },
            )
        });
        source.record_release_for(&self.context, cmd, ConsumerStage::Compute);
        if let Err(err) = res {
            return Err(self.failure.note(err));
        }
        self.counters.frames_recorded += 1;
        if statistics_due {
            self.counters.statistics_recorded += 1;
        }
        self.counters.last_frame_had_statistics = Some(statistics_due);
        Ok(())
    }

    fn release_slot_after_fence(&mut self, slot: SlotId) {
        let idx = slot.index();
        let raw = self.denoiser.collect_raw_slot(idx);
        let align = self.align_session.as_mut().map(|s| s.collect_slot(idx));
        let isp = self.isp.collect(idx);
        match (raw, align, isp) {
            (Ok(raw), align_res, Ok(isp)) => {
                let align_durs = match align_res {
                    Some(Ok(report)) => {
                        if self.slot_used_solver[idx] {
                            match report.solver {
                                Some(solver) if solver.status == InlineAlignStatus::AppliedImageFit => {}
                                Some(solver) => {
                                    self.failure
                                        .note(format!("inline alignment не сошёлся на слоте {idx}: {solver:?}"));
                                }
                                None => {
                                    self.failure
                                        .note(format!("нет диагностики решателя на Fold-слоте {idx}"));
                                }
                            }
                        }
                        report.stage_times_ms.map(|s| s.to_durations())
                    }
                    Some(Err(err)) => {
                        self.failure.note(err.to_string());
                        return;
                    }
                    None => Some([Duration::ZERO; 5]),
                };
                self.counters.frames_released += 1;
                if let Some(stats) = raw.awb_statistics {
                    self.counters.statistics_collected += 1;
                    self.last_awb = Some(stats);
                }
                match (
                    find_span_duration(&raw.gpu_time, "fused-pass1a-pack"),
                    find_span_duration(&raw.gpu_time, "fused-pass1b-hot"),
                    align_durs,
                    find_span_duration(&raw.gpu_time, "fused-pass2-anchor"),
                    find_span_duration(&raw.gpu_time, "fused-pass3a-temporal"),
                    find_span_duration(&raw.gpu_time, "fused-pass3b-spatial"),
                    find_span_duration(&isp.isp_gpu_time, "isp-end"),
                ) {
                    (Some(p1a), Some(p1b), Some(ad), Some(p2), Some(p3a), Some(p3b), Some(isp_d)) => {
                        self.times
                            .record_frame(&[p1a, p1b, ad[0], ad[1], ad[2], ad[3], ad[4], p2, p3a, p3b, isp_d]);
                    }
                    _ => self.times.record_unmeasured_frame(),
                }
            }
            (Err(e), _, _) => {
                self.failure.note(e.to_string());
            }
            (_, _, Err(e)) => {
                self.failure.note(e.to_string());
            }
        }
    }
}

impl BenchWork for DenoiseProfileWork {
    fn workload(&mut self) -> &mut dyn SaturationWorkload {
        &mut *self
    }
    fn slots(&self) -> usize {
        self.isp.frame_slots()
    }
    fn pass_times(&self) -> PassTimeSummary {
        self.times.summary()
    }
    fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
    }
    fn finish(&mut self) -> Result<(), String> {
        self.context.wait_idle().map_err(|e| e.to_string())?;
        self.reset_state();
        self.last_awb = None;
        for frame_index in 0..u64::from(DEFAULT_DIGEST_FRAMES) {
            let statistics_due =
                self.config.stages.contains(IspStage::AwbStatistics) && self.config.statistics_due(frame_index);
            let awb_mode = if statistics_due {
                FrontPassAwbMode::Compute
            } else {
                FrontPassAwbMode::Skip
            };
            self.run_blocking_frame(frame_index, DIGEST_STREAM, awb_mode)?;
        }
        Ok(())
    }
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        let mut parts = isp_output_digest(&self.isp, self.last_awb.as_ref())?;
        if let Some(anchored) = self.denoiser.latest_anchored_history() {
            let mut values_hash = Fnv1a64::new();
            values_hash.update(
                &read_storage_image_bytes(anchored.values_dn, anchored.current_use).map_err(|e| e.to_string())?,
            );
            let mut counts_hash = Fnv1a64::new();
            counts_hash.update(
                &anchored
                    .counts
                    .read_bytes_blocking(anchored.current_use)
                    .map_err(|e| e.to_string())?,
            );
            parts.push(DigestPart {
                label: HISTORY_VALUES_PART_LABEL,
                digest: values_hash.finish(),
            });
            parts.push(DigestPart {
                label: HISTORY_COUNTS_PART_LABEL,
                digest: counts_hash.finish(),
            });
        }
        Ok(WorkloadDigest::from_parts(parts))
    }
    fn output_pixels(&mut self) -> Result<Option<OutputPixels>, String> {
        isp_output_pixels(&self.isp)
    }
    fn digest_note(&self) -> Option<String> {
        Some(format!("digest_after_reset_frames={DEFAULT_DIGEST_FRAMES}"))
    }
    fn extras(&self) -> WorkloadExtras {
        let created_now = self.isp.variant_stats().created_in_frame;
        let mut memory = GpuMemoryReport::default();
        memory.push("raw_frames", self.raw_gpu_bytes);
        memory.push("fused_denoise", self.denoiser.memory_bytes().total());
        if let Some(session) = &self.align_session {
            memory.push("inline_alignment", session.memory_bytes());
        }
        push_viewfinder_image_memory(&mut memory, &self.isp);
        WorkloadExtras {
            pipelines_created_during_run: Some(created_now.saturating_sub(self.pipelines_created_before_run)),
            gpu_memory: Some(memory),
            ..WorkloadExtras::default()
        }
    }
}

impl GpuWorkloadExecutor {
    /// Собирает работу `DenoiseProfile`: раздельная база `SplitCellOnly` или детальный профиль проходов
    /// `FusedDenoiser` ± `InlineAlignmentSession` ± `HotPixels`.
    pub(super) fn build_denoise_profile(
        &self,
        variant: DenoiseProfileVariant,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let params = self.inputs.params(PipelineKind::Viewfinder)?;
        let mut config = viewfinder_variant::configure(ViewfinderVariant::Product, self.viewfinder_config());
        scene.apply_to(&mut config.content);
        match variant {
            DenoiseProfileVariant::SplitCellOnly => {
                let work = SplitScreenPreviewWork::new(&self.context, config, params).map_err(build_err)?;
                Ok(Box::new(work))
            }
            DenoiseProfileVariant::Fused {
                grid,
                spatial,
                align,
                hot_pixels,
            } => {
                let sequence = staged_work::stage_sequence(scene);
                let work = DenoiseProfileWork::new(
                    &self.context,
                    config,
                    params,
                    sequence,
                    grid,
                    spatial.into_model(),
                    align,
                    hot_pixels,
                )
                .map_err(build_err)?;
                Ok(Box::new(work))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_profile_grid_matches_screen_1080p_and_4k_extents() {
        let mut cfg_screen = ViewfinderSaturationConfig::default();
        let (_, screen_plan) = resolve_profile_grid(&mut cfg_screen, DenoiseProfileGrid::Screen1440x1080).unwrap();
        assert_eq!(screen_plan.output_cells.width, 1440);
        assert_eq!(screen_plan.output_cells.height, 1080);

        let mut cfg_1080p = ViewfinderSaturationConfig::default();
        let (_, p1080) = resolve_profile_grid(&mut cfg_1080p, DenoiseProfileGrid::Video1080p).unwrap();
        assert_eq!(p1080.output_cells.width * 2, 1920);
        assert_eq!(p1080.output_cells.height * 2, 1080);

        let mut cfg_4k = ViewfinderSaturationConfig::default();
        let (_, p4k) = resolve_profile_grid(&mut cfg_4k, DenoiseProfileGrid::Video4k).unwrap();
        assert_eq!(p4k.output_cells.width * 2, 4096);
        assert_eq!(p4k.output_cells.height * 2, 2304);
    }
}
