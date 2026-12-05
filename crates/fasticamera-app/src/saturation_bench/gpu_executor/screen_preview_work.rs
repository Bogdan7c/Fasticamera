//! Работы группы `denoise_screen` (сессия `08c`, решение `218`): превью под размер экрана 1080×1440.
//!
//! * [`SplitScreenPreviewWork`] — `ViewfinderFrontPass::record_preview_grid` (`AreaBox` в `CellImageDn`) → `ViewfinderIsp`;
//! * [`FusedScreenPreviewWork`] — `FusedDenoiser::record_preview_raw` (`AreaBox` + `K_eff` шума) → `ViewfinderIsp`.

mod parity;

use ash::vk;
use camera_contract::geometry::PixelRect;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::SpatialParams;
use denoise_model::{FusedSpatialMode, HistorySampler, MemoryResetCause, NoiseCheckParams};
use denoise_vulkan::{FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile, FusedRawConfig, FusedRawFrame};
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
    DEFAULT_DIGEST_FRAMES, GpuMemoryReport, PASS_LOG_CAPACITY_FRAMES, PlaneShift, PreviousFrameShift, RawFrameHolder,
    SequenceConfig, SequenceFrameFacts, ViewfinderCounters, ViewfinderSaturationConfig, synthesize_raw10,
    synthesize_sequence, synthetic_raw10_holder,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, IspStage, PreviewGridPlan, PreviewResolutionPolicy, PreviewSamplingMode,
    ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry, ViewfinderIsp,
};

use super::fused_work::{
    CleanedIspArgs, DIGEST_STREAM, FUSED_PASS_LABELS, FailureSlot, WARMUP_SLOT, WINDOW_STREAM, build_err,
    find_span_duration, isp_output_digest, isp_output_pixels, push_viewfinder_image_memory, record_isp_cleaned,
    sequence_facts_for,
};
use super::{BenchWork, BuildError, GpuWorkloadExecutor, PipelineKind, SceneOverride, staged_work, viewfinder_variant};
use crate::saturation_bench::catalog::{BenchScene, FusedViewfinderBenchMode, ViewfinderVariant};
use crate::saturation_bench::extras::WorkloadExtras;
use crate::saturation_bench::stage_parity::{StageParityOutcome, StageParityRequest};
use crate::saturation_bench::temporal_stage::adapter::{HISTORY_COUNTS_PART_LABEL, HISTORY_VALUES_PART_LABEL};
use crate::saturation_bench::temporal_stage::facts::temporal_facts;

/// Логический размер экрана OnePlus 11 для 1080×1440 превью на 4:3 сенсоре.
const PREVIEW_DISPLAY_LOGICAL: vk::Extent2D = vk::Extent2D {
    width: 1080,
    height: 2412,
};

const SPLIT_PASS_LABELS: [&str; 2] = ["front_pass", "isp-end"];

pub(super) fn resolve_screen_preview_plan(
    config: &ViewfinderSaturationConfig,
) -> Result<(ViewfinderGeometry, PreviewGridPlan), String> {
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
            display_logical: PREVIEW_DISPLAY_LOGICAL,
        },
    )
    .map_err(|e| e.to_string())?;
    Ok((full_geometry, plan))
}

/// Переводит сдвиг из пикселей полного сенсора в пиксели мозаики сетки превью, чтобы временной слой
/// на уменьшенной сетке получал сдвиг в своих единицах (`preview_cells * 2`).
pub(super) fn scale_facts_for_preview(mut facts: SequenceFrameFacts, plan: &PreviewGridPlan) -> SequenceFrameFacts {
    if let PreviewSamplingMode::AreaBox { scale_x, scale_y } = plan.sampling {
        if let PreviousFrameShift::Known(shift) = facts.to_previous_frame {
            facts.to_previous_frame = PreviousFrameShift::Known(PlaneShift {
                dx: shift.dx / scale_x,
                dy: shift.dy / scale_y,
            });
        }
        facts.to_sequence_start = PlaneShift {
            dx: facts.to_sequence_start.dx / scale_x,
            dy: facts.to_sequence_start.dy / scale_y,
        };
    }
    facts
}

/// Разделённый путь 1080×1440 через `ViewfinderFrontPass::record_preview_grid` без шумодава (`ds_split_1080`).
pub(super) struct SplitScreenPreviewWork {
    isp: ViewfinderIsp,
    front: ViewfinderFrontPass,
    params: IspParams,
    full_geometry: ViewfinderGeometry,
    plan: PreviewGridPlan,
    config: ViewfinderSaturationConfig,
    source: MosaicSource,
    _holder: Box<dyn RawFrameHolder>,
    context: GpuContext,
    times: PassTimeLog,
    counters: ViewfinderCounters,
    last_awb: Option<AwbStatistics>,
    pipelines_created_before_run: u64,
    failure: FailureSlot,
}

impl SplitScreenPreviewWork {
    pub(super) fn new(
        context: &GpuContext,
        config: ViewfinderSaturationConfig,
        params: IspParams,
    ) -> Result<Self, String> {
        config.validate().map_err(|e| e.to_string())?;
        let raw = synthesize_raw10(config.frame_size, config.content, config.raw10_row_padding_bytes)
            .map_err(|e| e.to_string())?;
        let holder = synthetic_raw10_holder(context, &raw).map_err(|e| e.to_string())?;
        let source = holder.source();
        let (full_geometry, plan) = resolve_screen_preview_plan(&config)?;
        let front_config = ViewfinderFrontPassConfig {
            frame_slots: config.isp.frame_slots,
            awb_statistics: config.isp.awb_statistics,
            lens_shading_map: config.isp.lens_shading_map,
            largest_mosaic: config.isp.largest_mosaic,
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        };
        let mut work = Self {
            isp: ViewfinderIsp::new(context, &config.isp).map_err(|e| e.to_string())?,
            front: ViewfinderFrontPass::new(context, &front_config).map_err(|e| e.to_string())?,
            params,
            full_geometry,
            plan,
            config,
            source,
            _holder: holder,
            context: context.clone(),
            times: PassTimeLog::new(&SPLIT_PASS_LABELS, PASS_LOG_CAPACITY_FRAMES),
            counters: ViewfinderCounters::default(),
            last_awb: None,
            pipelines_created_before_run: 0,
            failure: FailureSlot::default(),
        };
        work.warm_up()?;
        work.pipelines_created_before_run = work.isp.variant_stats().created_in_frame;
        Ok(work)
    }

    fn warm_up(&mut self) -> Result<(), String> {
        let mut modes = vec![FrontPassAwbMode::Compute];
        if self.config.awb_statistics_every_n_frames > 1 {
            modes.push(FrontPassAwbMode::Skip);
        }
        for awb_mode in modes {
            let mut inner_err: Option<String> = None;
            run_one_shot_blocking(&self.context, |cmd| {
                self.source
                    .record_acquire_for(&self.context, cmd, ConsumerStage::Compute);
                let res = self
                    .front
                    .record_preview_grid(
                        cmd,
                        &ViewfinderFrontFrame {
                            source: &self.source,
                            params: &self.params,
                            geometry: self.full_geometry,
                            awb_mode,
                            frame_slot: WARMUP_SLOT,
                            stream: WINDOW_STREAM,
                            sequence: 0,
                        },
                        &self.plan,
                    )
                    .map_err(|e| e.to_string())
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
                                frame_index: 0,
                                slot: WARMUP_SLOT,
                            },
                        )
                    });
                self.source
                    .record_release_for(&self.context, cmd, ConsumerStage::Compute);
                if let Err(err) = res {
                    inner_err = Some(err.clone());
                    return Err(GpuError::InvalidState { what: err });
                }
                Ok(())
            })
            .map_err(|e| inner_err.unwrap_or_else(|| e.to_string()))?;
            self.front.collect(WARMUP_SLOT).map_err(|e| e.to_string())?;
            self.isp.collect(WARMUP_SLOT).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

impl SaturationWorkload for SplitScreenPreviewWork {
    fn record_frame(&mut self, recording: FrameRecording) -> Result<(), GpuError> {
        let slot = recording.slot().index();
        let slots = self.isp.frame_slots();
        if slot >= slots {
            return Err(self.failure.note(format!("слот {slot} >= {slots}")));
        }
        let frame_index = recording.frame_index();
        let statistics_due =
            self.config.stages.contains(IspStage::AwbStatistics) && self.config.statistics_due(frame_index);
        let awb_mode = if statistics_due {
            FrontPassAwbMode::Compute
        } else {
            FrontPassAwbMode::Skip
        };
        let cmd = recording.command_buffer();
        self.source
            .record_acquire_for(&self.context, cmd, ConsumerStage::Compute);
        let res = self
            .front
            .record_preview_grid(
                cmd,
                &ViewfinderFrontFrame {
                    source: &self.source,
                    params: &self.params,
                    geometry: self.full_geometry,
                    awb_mode,
                    frame_slot: slot,
                    stream: WINDOW_STREAM,
                    sequence: frame_index,
                },
                &self.plan,
            )
            .map_err(|e| e.to_string())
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
        self.source
            .record_release_for(&self.context, cmd, ConsumerStage::Compute);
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
        let front = self.front.collect(slot.index());
        let isp = self.isp.collect(slot.index());
        match (front, isp) {
            (Ok(front), Ok(isp)) => {
                self.counters.frames_released += 1;
                if let Some(stats) = front.awb_statistics {
                    self.counters.statistics_collected += 1;
                    self.last_awb = Some(stats);
                }
                match (
                    find_span_duration(&front.front_gpu_time, "front-end"),
                    find_span_duration(&isp.isp_gpu_time, "isp-end"),
                ) {
                    (Some(a), Some(b)) => self.times.record_frame(&[a, b]),
                    _ => self.times.record_unmeasured_frame(),
                }
            }
            (Err(e), _) => {
                self.failure.note(e.to_string());
            }
            (_, Err(e)) => {
                self.failure.note(e.to_string());
            }
        }
    }
}

impl BenchWork for SplitScreenPreviewWork {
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
    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        Ok(WorkloadDigest::from_parts(isp_output_digest(
            &self.isp,
            self.last_awb.as_ref(),
        )?))
    }
    fn output_pixels(&mut self) -> Result<Option<OutputPixels>, String> {
        isp_output_pixels(&self.isp)
    }
    fn digest_note(&self) -> Option<String> {
        self.counters.last_frame_had_statistics.map(|had| {
            if had {
                "last_frame=awb_statistics".to_owned()
            } else {
                "last_frame=no_awb_statistics".to_owned()
            }
        })
    }
    fn extras(&self) -> WorkloadExtras {
        let created_now = self.isp.variant_stats().created_in_frame;
        let mut memory = GpuMemoryReport::default();
        let size = self.config.frame_size;
        let row_stride = u64::from(size.width / 4 * 5 + self.config.raw10_row_padding_bytes);
        memory.push("raw_frames", row_stride * u64::from(size.height));
        memory.push("cleaned_cell_image", self.front.plane_memory_bytes());
        push_viewfinder_image_memory(&mut memory, &self.isp);
        WorkloadExtras {
            pipelines_created_during_run: Some(created_now.saturating_sub(self.pipelines_created_before_run)),
            gpu_memory: Some(memory),
            ..WorkloadExtras::default()
        }
    }
}

/// Прямой RAW-путь слитого шумодава в сетке превью 1080×1440 (`FusedDenoiser::record_preview_raw`).
struct FusedScreenPreviewWork {
    isp: ViewfinderIsp,
    denoiser: FusedDenoiser,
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
    failure: FailureSlot,
}

impl FusedScreenPreviewWork {
    fn new(
        context: &GpuContext,
        config: ViewfinderSaturationConfig,
        params: IspParams,
        sequence: SequenceConfig,
        sampler: HistorySampler,
        spatial_mode: FusedSpatialMode,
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
        let (full_geometry, plan) = resolve_screen_preview_plan(&config)?;
        // Память шумодава выделяется под размер превью (capacity_cells × 2), а не под полные 12 Мп.
        let capacity_extent = vk::Extent2D {
            width: plan.capacity_cells.width * 2,
            height: plan.capacity_cells.height * 2,
        };
        let temporal_params = super::super::fused_stage::adapter::bench_temporal_params(sampler)?;
        let denoiser = FusedDenoiser::new(
            context,
            &FusedDenoiserConfig {
                extent: capacity_extent,
                frame_slots: config.isp.frame_slots,
                hot_enabled: true,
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
                pipeline_profile: FusedPipelineProfile::All,
            },
        )
        .map_err(|e| e.to_string())?;

        let mut work = Self {
            isp: ViewfinderIsp::new(context, &config.isp).map_err(|e| e.to_string())?,
            denoiser,
            params,
            full_geometry,
            plan,
            config,
            sequence,
            sources,
            _holders: holders,
            raw_gpu_bytes,
            context: context.clone(),
            times: PassTimeLog::new(&FUSED_PASS_LABELS, PASS_LOG_CAPACITY_FRAMES),
            counters: ViewfinderCounters::default(),
            last_awb: None,
            pipelines_created_before_run: 0,
            failure: FailureSlot::default(),
        };
        work.warm_up()?;
        work.denoiser.reset(MemoryResetCause::Explicit);
        work.pipelines_created_before_run = work.isp.variant_stats().created_in_frame;
        Ok(work)
    }

    fn run_blocking_frame(
        &mut self,
        frame_index: u64,
        stream: StreamGeneration,
        awb_mode: FrontPassAwbMode,
    ) -> Result<(), String> {
        let seq_facts = scale_facts_for_preview(sequence_facts_for(&self.sequence, frame_index, stream), &self.plan);
        let temporal = temporal_facts(&seq_facts).map_err(|e| e.to_string())?;
        self.denoiser.prepare_frame(&temporal);
        let source = self.sources[(frame_index % self.sources.len() as u64) as usize];
        let mut inner_err: Option<String> = None;
        run_one_shot_blocking(&self.context, |cmd| {
            source.record_acquire_for(&self.context, cmd, ConsumerStage::Compute);
            let res = self
                .denoiser
                .record_preview_raw(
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
                )
                .map_err(|e| e.to_string())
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

impl SaturationWorkload for FusedScreenPreviewWork {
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
        let res = self
            .denoiser
            .record_preview_raw(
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
            )
            .map_err(|e| e.to_string())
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
        let raw = self.denoiser.collect_raw_slot(slot.index());
        let isp = self.isp.collect(slot.index());
        match (raw, isp) {
            (Ok(raw), Ok(isp)) => {
                self.counters.frames_released += 1;
                if let Some(stats) = raw.awb_statistics {
                    self.counters.statistics_collected += 1;
                    self.last_awb = Some(stats);
                }
                match (
                    find_span_duration(&raw.gpu_time, "fused-pass1a-pack"),
                    find_span_duration(&raw.gpu_time, "fused-pass1b-hot"),
                    find_span_duration(&raw.gpu_time, "fused-pass2-anchor"),
                    find_span_duration(&raw.gpu_time, "fused-pass3a-temporal"),
                    find_span_duration(&raw.gpu_time, "fused-pass3b-spatial"),
                    find_span_duration(&isp.isp_gpu_time, "isp-end"),
                ) {
                    (Some(p1a), Some(p1b), Some(p2), Some(p3a), Some(p3b), Some(isp_d)) => {
                        self.times.record_frame(&[p1a, p1b, p2, p3a, p3b, isp_d])
                    }
                    _ => self.times.record_unmeasured_frame(),
                }
            }
            (Err(e), _) => {
                self.failure.note(e.to_string());
            }
            (_, Err(e)) => {
                self.failure.note(e.to_string());
            }
        }
    }
}

impl BenchWork for FusedScreenPreviewWork {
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
        self.denoiser.reset(MemoryResetCause::Explicit);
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
        memory.push("fused_denoise_screen", self.denoiser.memory_bytes().total());
        push_viewfinder_image_memory(&mut memory, &self.isp);
        WorkloadExtras {
            pipelines_created_during_run: Some(created_now.saturating_sub(self.pipelines_created_before_run)),
            gpu_memory: Some(memory),
            ..WorkloadExtras::default()
        }
    }
}

impl GpuWorkloadExecutor {
    /// Собирает работу `ScreenPreviewViewfinder`: превью 1080×1440 (`SplitCellOnly` или `Fused`).
    pub(super) fn build_screen_preview_viewfinder(
        &self,
        mode: FusedViewfinderBenchMode,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let params = self.inputs.params(PipelineKind::Viewfinder)?;
        let mut config = viewfinder_variant::configure(ViewfinderVariant::Product, self.viewfinder_config());
        scene.apply_to(&mut config.content);
        match mode {
            FusedViewfinderBenchMode::SplitCellOnly => {
                let work = SplitScreenPreviewWork::new(&self.context, config, params).map_err(build_err)?;
                Ok(Box::new(work))
            }
            FusedViewfinderBenchMode::Fused { sampler, spatial } => {
                let sequence = staged_work::stage_sequence(scene);
                let work = FusedScreenPreviewWork::new(
                    &self.context,
                    config,
                    params,
                    sequence,
                    sampler.into_model(),
                    spatial.into_model(),
                )
                .map_err(build_err)?;
                Ok(Box::new(work))
            }
        }
    }

    /// Пошаговый паритет превью под размер экрана (CPU `resample_mosaic_area_box` + `run_fused_reference_frame` c `K_eff`).
    pub(super) fn screen_preview_stage_parity(
        &self,
        mode: FusedViewfinderBenchMode,
        scene: BenchScene,
    ) -> StageParityOutcome {
        let scene_override = match super::scene_choice::scene_override(
            crate::saturation_bench::catalog::WorkloadKind::ScreenPreviewViewfinder { mode },
            scene,
        ) {
            Ok(s) => s,
            Err(error) => {
                return StageParityOutcome::Unavailable {
                    reason: error.to_string(),
                };
            }
        };
        let params = match self.inputs.params(PipelineKind::Viewfinder) {
            Ok(params) => params,
            Err(error) => {
                return StageParityOutcome::Unavailable {
                    reason: format!("параметры строки: {error}"),
                };
            }
        };
        let vf_config = self.viewfinder_config();
        let req = StageParityRequest {
            context: &self.context,
            params: &params,
            frame_size: parity::PROBE_FRAME_SIZE,
            sequence: staged_work::stage_sequence(scene_override),
            frames: DEFAULT_DIGEST_FRAMES,
        };
        parity::measure(mode, vf_config, &req)
    }
}
