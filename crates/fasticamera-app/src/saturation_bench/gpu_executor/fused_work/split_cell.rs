//! Разделённый путь через `FrontPassOutputStorage::CellImageDn` (`RGBA16F 0..1024`) без шумодава (`df_split_cell`).

use camera_contract::geometry::PixelRect;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::saturation::{
    FrameRecording, OutputPixels, PassTimeLog, PassTimeSummary, SaturationWorkload, SlotId, WorkloadDigest,
};
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatistics;
use isp_vulkan::quality::MosaicStageSlot;
use isp_vulkan::saturation::{
    GpuMemoryReport, PASS_LOG_CAPACITY_FRAMES, RawFrameHolder, ViewfinderCounters, ViewfinderSaturationConfig,
    synthesize_raw10, synthetic_raw10_holder,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, IspStage, ViewfinderFrontFrame, ViewfinderFrontPass,
    ViewfinderFrontPassConfig, ViewfinderGeometry, ViewfinderIsp,
};

use super::{
    CleanedIspArgs, FailureSlot, WARMUP_SLOT, WINDOW_STREAM, find_span_duration, isp_output_digest, isp_output_pixels,
    push_viewfinder_image_memory, record_isp_cleaned,
};
use crate::saturation_bench::extras::WorkloadExtras;
use crate::saturation_bench::gpu_executor::BenchWork;

const SPLIT_PASS_LABELS: [&str; 2] = ["front_pass", "isp-end"];

/// Разделённый путь через `FrontPassOutputStorage::CellImageDn` без шумодава (`df_split_cell`).
pub(super) struct SplitCellViewfinderWork {
    isp: ViewfinderIsp,
    front: ViewfinderFrontPass,
    params: IspParams,
    geometry: ViewfinderGeometry,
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

impl SplitCellViewfinderWork {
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
        let valid_area = PixelRect {
            left: 0,
            top: 0,
            size: config.frame_size,
        };
        let geometry = ViewfinderGeometry::from_crop(valid_area, &config.crop, config.sensor_orientation)
            .map_err(|e| e.to_string())?;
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
            geometry,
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
                    .record_with_mosaic_stage(
                        cmd,
                        &ViewfinderFrontFrame {
                            source: &self.source,
                            params: &self.params,
                            geometry: self.geometry,
                            awb_mode,
                            frame_slot: WARMUP_SLOT,
                            stream: WINDOW_STREAM,
                            sequence: 0,
                        },
                        MosaicStageSlot::Empty,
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

impl SaturationWorkload for SplitCellViewfinderWork {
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
            .record_with_mosaic_stage(
                cmd,
                &ViewfinderFrontFrame {
                    source: &self.source,
                    params: &self.params,
                    geometry: self.geometry,
                    awb_mode,
                    frame_slot: slot,
                    stream: WINDOW_STREAM,
                    sequence: frame_index,
                },
                MosaicStageSlot::Empty,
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

impl BenchWork for SplitCellViewfinderWork {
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
