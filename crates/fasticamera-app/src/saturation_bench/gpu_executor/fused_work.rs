//! Работы группы `denoise_fused` (сессия `08b`):
//! * [`split_cell::SplitCellViewfinderWork`] — `ViewfinderFrontPass` с выходом `CellImageDn` (`RGBA16F 0..1024`) -> `ViewfinderIsp`;
//! * [`FusedRawViewfinderWork`] — прямой путь `RAW10 -> FusedDenoiser -> CellImageDn -> ViewfinderIsp` + AWB.

mod split_cell;

use std::time::Duration;

use camera_contract::geometry::PixelRect;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::spatial::SpatialParams;
use denoise_model::{FusedSpatialMode, HistorySampler, MemoryResetCause, NoiseCheckParams};
use denoise_vulkan::{FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile, FusedRawConfig, FusedRawFrame};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::gpu_timing::TimestampCollect;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_bytes, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::saturation::{
    DigestPart, Fnv1a64, FrameRecording, OutputPixels, PassTimeLog, PassTimeSummary, SaturationWorkload, SlotId,
    WorkloadDigest, digest_counts, digest_storage_image, read_storage_image_pixels,
};
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatistics;
use isp_vulkan::normalized_plane::CleanedMosaic;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::saturation::{
    DEFAULT_DIGEST_FRAMES, GpuMemoryReport, PASS_LOG_CAPACITY_FRAMES, PlaneShift, PreviousFrameShift, RawFrameHolder,
    SequenceConfig, SequenceFrameFacts, ViewfinderCounters, ViewfinderSaturationConfig, image_bytes,
    synthesize_sequence, synthetic_raw10_holder,
};
use isp_vulkan::viewfinder::{FrontPassAwbMode, IspStage, ViewfinderCleanedFrame, ViewfinderGeometry, ViewfinderIsp};

use super::super::catalog::FusedViewfinderBenchMode;
use super::super::fused_stage::adapter::bench_temporal_params;
use super::super::temporal_stage::adapter::{HISTORY_COUNTS_PART_LABEL, HISTORY_VALUES_PART_LABEL};
use super::super::temporal_stage::facts::temporal_facts;
use super::*;

const IMAGE_PART_LABEL: &str = "image";
const AWB_STATISTICS_PART_LABEL: &str = "awb_statistics";
pub(super) const WARMUP_SLOT: usize = 0;
pub(super) const WINDOW_STREAM: StreamGeneration = StreamGeneration(1);
pub(super) const DIGEST_STREAM: StreamGeneration = StreamGeneration(2);

pub(super) const FUSED_PASS_LABELS: [&str; 6] = ["p1a_pack", "p1b_hot", "p2_anchor", "p3a_temp", "p3b_spat", "isp-end"];

#[derive(Default)]
pub(super) struct FailureSlot(Option<String>);

impl FailureSlot {
    pub(super) fn note(&mut self, message: String) -> GpuError {
        if self.0.is_none() {
            self.0 = Some(message.clone());
        }
        GpuError::InvalidState { what: message }
    }

    pub(super) fn take(&mut self) -> Option<String> {
        self.0.take()
    }
}

pub(super) fn build_err(what: impl std::fmt::Display) -> BuildError {
    BuildError(WorkloadFailure::new(FailureKind::BuildFailed, what.to_string()))
}

pub(super) fn find_span_duration(collect: &TimestampCollect, label: &str) -> Option<Duration> {
    let TimestampCollect::Ready(spans) = collect else {
        return None;
    };
    spans
        .spans
        .iter()
        .find(|span| span.to == label)
        .map(|span| Duration::from_nanos(span.duration_ns))
}

fn awb_statistics_words(statistics: &AwbStatistics) -> Vec<u32> {
    statistics
        .tiles()
        .iter()
        .flat_map(|tile| {
            [
                tile.sum_r,
                tile.sum_g,
                tile.sum_b,
                tile.used_cells,
                tile.saturated_cells,
            ]
        })
        .collect()
}

pub(super) struct CleanedIspArgs<'a> {
    pub(super) mosaic: CleanedMosaic<'a>,
    pub(super) stream: StreamGeneration,
    pub(super) params: &'a IspParams,
    pub(super) geometry: ViewfinderGeometry,
    pub(super) config: &'a ViewfinderSaturationConfig,
    pub(super) frame_index: u64,
    pub(super) slot: usize,
}

pub(super) fn record_isp_cleaned(
    isp: &mut ViewfinderIsp,
    command_buffer: ash::vk::CommandBuffer,
    args: CleanedIspArgs<'_>,
) -> Result<(), String> {
    isp.record_from_cleaned_mosaic(
        command_buffer,
        &ViewfinderCleanedFrame {
            mosaic: args.mosaic,
            expected_stream: args.stream,
            params: args.params,
            geometry: args.geometry,
            display_color_space: args.config.display,
            stages: args.config.stages.without(IspStage::AwbStatistics),
            frame: BackdropFrameNumber(args.frame_index + 1),
            frame_slot: args.slot,
            reader: args.config.reader,
        },
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub(super) fn sequence_facts_for(
    config: &SequenceConfig,
    frame_index: u64,
    stream: StreamGeneration,
) -> SequenceFrameFacts {
    let length = config.frames as u64;
    let current = (frame_index % length) as usize;
    let previous = ((frame_index + length - 1) % length) as usize;
    let offset = config.offset_of(current);
    SequenceFrameFacts {
        frame_in_sequence: current,
        sequence_length: config.frames,
        to_previous_frame: if frame_index == 0 {
            PreviousFrameShift::StreamStart
        } else {
            PreviousFrameShift::Known(PlaneShift::target_to_reference(offset, config.offset_of(previous)))
        },
        to_sequence_start: offset,
        exposure_relative_to_start: config.exposure.relative_to_start(current),
        previous_exposure_relative_to_start: config.exposure.relative_to_start(previous),
        noise: config.noise.facts(),
        stream,
        sequence: frame_index,
    }
}

pub(super) fn isp_output_digest(isp: &ViewfinderIsp, awb: Option<&AwbStatistics>) -> Result<Vec<DigestPart>, String> {
    let image = isp
        .image()
        .ok_or_else(|| "картинка видоискателя ещё не создана".to_owned())?;
    let digest = digest_storage_image(image.storage_image(), image.current_use(), image.content_extent())
        .map_err(|e| e.to_string())?;
    let mut parts = vec![DigestPart {
        label: IMAGE_PART_LABEL,
        digest,
    }];
    if let Some(statistics) = awb {
        parts.push(DigestPart {
            label: AWB_STATISTICS_PART_LABEL,
            digest: digest_counts(&awb_statistics_words(statistics)),
        });
    }
    Ok(parts)
}

pub(super) fn isp_output_pixels(isp: &ViewfinderIsp) -> Result<Option<OutputPixels>, String> {
    let image = isp
        .image()
        .ok_or_else(|| "картинка видоискателя ещё не создана".to_owned())?;
    read_storage_image_pixels(image.storage_image(), image.current_use(), image.content_extent())
        .map(Some)
        .map_err(|e| e.to_string())
}

pub(super) fn push_viewfinder_image_memory(report: &mut GpuMemoryReport, isp: &ViewfinderIsp) {
    if let Some(image) = isp.image() {
        let capacity = image.extent();
        report.push(
            "viewfinder_image",
            image_bytes(capacity.width, capacity.height, image.format()),
        );
    }
}

/// Прямой RAW-путь слитого шумодава: `RAW10 -> FusedDenoiser -> CellImageDn -> ViewfinderIsp`.
struct FusedRawViewfinderWork {
    isp: ViewfinderIsp,
    denoiser: FusedDenoiser,
    params: IspParams,
    geometry: ViewfinderGeometry,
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

impl FusedRawViewfinderWork {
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
        let valid_area = PixelRect {
            left: 0,
            top: 0,
            size: config.frame_size,
        };
        let geometry = ViewfinderGeometry::from_crop(valid_area, &config.crop, config.sensor_orientation)
            .map_err(|e| e.to_string())?;
        let valid_extent = ash::vk::Extent2D {
            width: config.frame_size.width,
            height: config.frame_size.height,
        };
        let temporal_params = bench_temporal_params(sampler)?;
        let denoiser = FusedDenoiser::new(
            context,
            &FusedDenoiserConfig {
                extent: valid_extent,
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
            geometry,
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
        let seq_facts = sequence_facts_for(&self.sequence, frame_index, stream);
        let temporal = temporal_facts(&seq_facts).map_err(|e| e.to_string())?;
        self.denoiser.prepare_frame(&temporal);
        let source = self.sources[(frame_index % self.sources.len() as u64) as usize];
        let mut inner_err: Option<String> = None;
        run_one_shot_blocking(&self.context, |cmd| {
            source.record_acquire_for(&self.context, cmd, ConsumerStage::Compute);
            let res = self
                .denoiser
                .record_from_raw(
                    cmd,
                    &FusedRawFrame {
                        source: &source,
                        params: &self.params,
                        geometry: self.geometry,
                        awb_mode,
                        frame_slot: WARMUP_SLOT,
                        stream,
                        sequence: frame_index,
                    },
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
                            geometry: self.geometry,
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

impl SaturationWorkload for FusedRawViewfinderWork {
    fn record_frame(&mut self, recording: FrameRecording) -> Result<(), GpuError> {
        let slot = recording.slot().index();
        let slots = self.isp.frame_slots();
        if slot >= slots {
            return Err(self.failure.note(format!("слот {slot} >= {slots}")));
        }
        let frame_index = recording.frame_index();
        let seq_facts = sequence_facts_for(&self.sequence, frame_index, WINDOW_STREAM);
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
            .record_from_raw(
                cmd,
                &FusedRawFrame {
                    source: &source,
                    params: &self.params,
                    geometry: self.geometry,
                    awb_mode,
                    frame_slot: slot,
                    stream: WINDOW_STREAM,
                    sequence: frame_index,
                },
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
                        geometry: self.geometry,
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

impl BenchWork for FusedRawViewfinderWork {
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
        memory.push("fused_denoise", self.denoiser.memory_bytes().total());
        push_viewfinder_image_memory(&mut memory, &self.isp);
        WorkloadExtras {
            pipelines_created_during_run: Some(created_now.saturating_sub(self.pipelines_created_before_run)),
            gpu_memory: Some(memory),
            ..WorkloadExtras::default()
        }
    }
}

impl GpuWorkloadExecutor {
    /// Собирает работу `FusedRawViewfinder`: разделённый `CellImageDn` или слитый `FusedDenoiser -> CellImageDn -> ISP`.
    pub(super) fn build_fused_raw_viewfinder(
        &self,
        mode: FusedViewfinderBenchMode,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let params = self.inputs.params(PipelineKind::Viewfinder)?;
        let mut config = viewfinder_variant::configure(ViewfinderVariant::Product, self.viewfinder_config());
        scene.apply_to(&mut config.content);
        match mode {
            FusedViewfinderBenchMode::SplitCellOnly => {
                let work =
                    split_cell::SplitCellViewfinderWork::new(&self.context, config, params).map_err(build_err)?;
                Ok(Box::new(work))
            }
            FusedViewfinderBenchMode::Fused { sampler, spatial } => {
                let sequence = staged_work::stage_sequence(scene);
                let work = FusedRawViewfinderWork::new(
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
}
