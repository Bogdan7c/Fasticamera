//! Работы групп `video_chain_16b` и `video_lut_parity` (сессия `16b`):
//! единый видео-конвейер `PreviewResolutionPolicy::VideoCrop → FrontPass/FusedDenoiser → VideoFastIsp`
//! без второго прохода на GPU.

mod denoise_summaries;
mod front;
#[cfg(test)]
mod product_tests;
mod summary;
mod warp;

use ash::vk;
use camera_contract::geometry::PixelRect;
use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::saturation::{
    DigestPart, FrameRecording, OutputPixels, PassTimeLog, PassTimeSummary, SaturationWorkload, SlotId, WorkloadDigest,
    digest_counts, digest_storage_image, read_storage_image_pixels,
};
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatistics;
use isp_vulkan::normalized_plane::{CleanedCellImage, CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::saturation::{
    DEFAULT_DIGEST_FRAMES, GpuMemoryReport, PASS_LOG_CAPACITY_FRAMES, RawFrameHolder, ViewfinderCounters,
    ViewfinderSaturationConfig,
};
use isp_vulkan::video::{
    VideoEncoderOutput, VideoFastIsp, VideoFastIspConfig, VideoRecordWindow, VideoTailColorMode, VideoWarpGrid,
    VideoWarpInput,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, IspStage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderGeometry,
};
use look_contract::ToneBaseModel;
use render_loop::video_processing_area::VideoProcessingArea;
use video_contract::{HorizonBehavior, StabilizationMode};
use video_stabilization::{FramingPolicy, HorizonLevelingCropPolicy, ProcessingFieldRequest};

use self::front::VideoChainFront;
use self::summary::SummaryRun;
use super::fused_work::{DIGEST_STREAM, FailureSlot, WARMUP_SLOT, WINDOW_STREAM, build_err};
use super::{BenchWork, BuildError, GpuWorkloadExecutor, PipelineKind, SceneOverride, viewfinder_variant};
use crate::saturation_bench::catalog::{
    BenchSummaryPlan, DenoiseProfileGrid, VideoChainBenchColorMode, VideoChainBenchDenoise, VideoChainBenchGrid,
    VideoChainBenchToneBase, VideoChainBenchWarp, ViewfinderVariant,
};
use crate::saturation_bench::extras::WorkloadExtras;

/// Запас ячеек старых строк `video_stab_07` с варпом: прежняя продуктовая константа (до пакета `P1` сессии `11a`),
/// сохранена как эталон для сравнения с прежними отчётами.
const LEGACY_ACTIVE_STAB_MARGIN_CELLS: (u32, u32) = (64, 456);

/// Прежний минимальный запас режима без стабилизации (до пакета `P1` сессии `11a`).
const LEGACY_OFF_STAB_MARGIN_CELLS: (u32, u32) = (64, 72);

const IMAGE_PART_LABEL: &str = "image";
const AWB_STATISTICS_PART_LABEL: &str = "awb_statistics";

struct VideoChainWork {
    front: VideoChainFront,
    video_isp: VideoFastIsp,
    /// Сводки хвоста и уровней строки (`shader_summary_cost`); у прежних строк — режим `Off`, путь не меняется.
    summary: SummaryRun,
    warp_grid: Option<VideoWarpGrid>,
    params: IspParams,
    full_geometry: ViewfinderGeometry,
    plan: PreviewGridPlan,
    config: ViewfinderSaturationConfig,
    sources: Vec<MosaicSource>,
    _holders: Vec<Box<dyn RawFrameHolder>>,
    raw_gpu_bytes: u64,
    context: GpuContext,
    times: PassTimeLog,
    counters: ViewfinderCounters,
    last_awb: Option<AwbStatistics>,
    failure: FailureSlot,
}

fn target_extent_for(grid: VideoChainBenchGrid) -> (vk::Extent2D, DenoiseProfileGrid) {
    match grid {
        VideoChainBenchGrid::Uhd4k => (
            vk::Extent2D {
                width: 3840,
                height: 2160,
            },
            DenoiseProfileGrid::Video4k,
        ),
        VideoChainBenchGrid::Fhd1080p => (
            vk::Extent2D {
                width: 1920,
                height: 1080,
            },
            DenoiseProfileGrid::Video1080p,
        ),
        // Профиль шумодава 720p в продукте тот же, что у 1080p (`VideoChainSpec::denoise_context`).
        VideoChainBenchGrid::Hd720p => (
            vk::Extent2D {
                width: 1280,
                height: 720,
            },
            DenoiseProfileGrid::Video1080p,
        ),
    }
}

fn tone_model_for(tone_base: VideoChainBenchToneBase) -> ToneBaseModel {
    match tone_base {
        VideoChainBenchToneBase::Agx => ToneBaseModel::Agx,
        VideoChainBenchToneBase::Aces => ToneBaseModel::Aces,
        VideoChainBenchToneBase::Filmic => ToneBaseModel::Filmic,
        VideoChainBenchToneBase::Legacy => ToneBaseModel::Legacy,
    }
}

fn tail_color_mode_for(color_mode: VideoChainBenchColorMode) -> VideoTailColorMode {
    match color_mode {
        VideoChainBenchColorMode::DualLut65 => VideoTailColorMode::DualLut65,
        VideoChainBenchColorMode::Exact => VideoTailColorMode::Exact,
    }
}

/// Режим стабилизации продуктовой строки стенда (`None` — строка старой группы с запасом «на глаз»).
fn product_field_request(warp: VideoChainBenchWarp) -> Option<ProcessingFieldRequest> {
    let request = |mode, horizon_behavior| ProcessingFieldRequest {
        mode,
        horizon_behavior,
        leveling_crop_policy: HorizonLevelingCropPolicy::FixedScale,
        framing: FramingPolicy::FullFieldOfView,
    };
    match warp {
        VideoChainBenchWarp::ProductOff => Some(ProcessingFieldRequest::UNSTABILIZED),
        VideoChainBenchWarp::ProductOffPixelExact => Some(ProcessingFieldRequest {
            framing: FramingPolicy::SensorPixelExact,
            ..ProcessingFieldRequest::UNSTABILIZED
        }),
        VideoChainBenchWarp::ProductStandard => Some(request(StabilizationMode::Standard, HorizonBehavior::Disabled)),
        VideoChainBenchWarp::ProductAction => Some(request(StabilizationMode::Action, HorizonBehavior::Disabled)),
        VideoChainBenchWarp::ProductHorizon4kLeveling => {
            Some(request(StabilizationMode::Horizon, HorizonBehavior::Leveling))
        }
        VideoChainBenchWarp::ProductHorizon360Lock => {
            Some(request(StabilizationMode::Horizon, HorizonBehavior::Full360Lock))
        }
        VideoChainBenchWarp::Off
        | VideoChainBenchWarp::LegacyProductOff
        | VideoChainBenchWarp::Action
        | VideoChainBenchWarp::Horizon4kLeveling
        | VideoChainBenchWarp::Horizon1080p360Lock => None,
    }
}

fn resolve_video_crop_plan(
    config: &mut ViewfinderSaturationConfig,
    target_extent: vk::Extent2D,
    stab_margin_cells: (u32, u32),
    warp: VideoChainBenchWarp,
) -> Result<(ViewfinderGeometry, PreviewGridPlan), String> {
    let uses_warp = !matches!(warp, VideoChainBenchWarp::Off);
    config.crop = if uses_warp {
        ViewfinderCrop::FULL_SENSOR
    } else {
        ViewfinderCrop {
            aspect: CropAspect::LongToShort { long: 16, short: 9 },
            ..config.crop
        }
    };
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: config.frame_size,
    };
    let full_geometry = ViewfinderGeometry::from_crop(valid_area, &config.crop, config.sensor_orientation)
        .map_err(|e| e.to_string())?;
    let margin = vk::Extent2D {
        width: stab_margin_cells.0,
        height: stab_margin_cells.1,
    };
    // Продуктовые строки меряют ту же политику, что строит поток рендера (`VideoProcessingArea`), без своей копии формул.
    let policy = if let Some(request) = product_field_request(warp) {
        VideoProcessingArea {
            request,
            chain_extent: target_extent,
            extra_margin_cells: (0, 0),
        }
        .policy(valid_area.size)
    } else if uses_warp {
        PreviewResolutionPolicy::VideoWarp {
            target_extent,
            stab_margin_cells: margin,
        }
    } else {
        PreviewResolutionPolicy::VideoCrop {
            target_extent,
            stab_margin_cells: margin,
        }
    };
    let plan = PreviewGridPlan::resolve(valid_area, &config.crop, config.sensor_orientation, policy)
        .map_err(|e| e.to_string())?;
    Ok((full_geometry, plan))
}

fn build_video_record_window(
    target_extent: vk::Extent2D,
    cleaned: CleanedMosaic<'_>,
    stream: StreamGeneration,
    isp_geometry: ViewfinderGeometry,
) -> Result<(CleanedCellImage<'_>, VideoRecordWindow), String> {
    let storage = cleaned.resolve_storage_for_stream(stream).map_err(|e| e.to_string())?;
    let CleanedMosaicStorage::CellImageDn(cell_img) = storage else {
        return Err("video_chain_16b ожидает CleanedMosaicStorage::CellImageDn".to_owned());
    };
    let clean_cells = CleanedCellImage::cell_extent(cell_img.mosaic_extent());
    let crop_cx = ((clean_cells.width.saturating_sub(target_extent.width / 2)) / 2) as i32;
    let crop_cy = ((clean_cells.height.saturating_sub(target_extent.height / 2)) / 2) as i32;
    let origin = cell_img.origin_in_valid_area();
    let window = VideoRecordWindow {
        valid_area_size: isp_geometry.valid_area.size,
        output_origin_in_valid: vk::Offset2D {
            x: origin.x + crop_cx * 2,
            y: origin.y + crop_cy * 2,
        },
        cell_crop_offset: vk::Offset2D { x: crop_cx, y: crop_cy },
    };
    Ok((cell_img, window))
}

impl VideoChainWork {
    #[expect(
        clippy::too_many_arguments,
        reason = "сборка единой видеоцепочки 16b/07 по конфигу каталога"
    )]
    fn new(
        context: &GpuContext,
        mut config: ViewfinderSaturationConfig,
        params: IspParams,
        grid: VideoChainBenchGrid,
        stab_margin_cells: (u32, u32),
        denoise: VideoChainBenchDenoise,
        color_mode: VideoChainBenchColorMode,
        warp: VideoChainBenchWarp,
        summary: BenchSummaryPlan,
        scene: SceneOverride,
    ) -> Result<Self, String> {
        config.validate().map_err(|e| e.to_string())?;
        let (target_extent, profile_grid) = target_extent_for(grid);
        let effective_margin = if matches!(warp, VideoChainBenchWarp::Off) {
            stab_margin_cells
        } else {
            (64, 144)
        };
        let (full_geometry, plan) = resolve_video_crop_plan(&mut config, target_extent, effective_margin, warp)?;
        let mut built = VideoChainFront::build(context, &config, &plan, profile_grid, denoise, scene)?;
        let warp_grid = warp::build_bench_warp_grid(config.frame_size, target_extent, config.sensor_orientation, warp)?;
        let slots = config.isp.frame_slots;
        let mut video_isp = VideoFastIsp::new(
            context,
            &VideoFastIspConfig {
                color_mode: tail_color_mode_for(color_mode),
                format_policy: config.isp.storage_format.policy(),
                lens_shading_limits: config.isp.lens_shading_map,
                look_lut_limits: config.isp.look_lut,
                ..VideoFastIspConfig::product(slots, target_extent)
            },
        )
        .map_err(|e| e.to_string())?;
        // Двойники со сводкой строятся ДО прогрева: в измеряемых кадрах пайплайнов не создаётся.
        let summary = SummaryRun::new(summary, denoise)?;
        summary.prepare(&mut video_isp, &mut built.front, &plan)?;

        let sources = built.holders.iter().map(|h| h.source()).collect();
        let mut work = Self {
            front: built.front,
            video_isp,
            summary,
            warp_grid,
            params,
            full_geometry,
            plan,
            config,
            sources,
            _holders: built.holders,
            raw_gpu_bytes: built.raw_gpu_bytes,
            context: context.clone(),
            times: PassTimeLog::new(built.pass_labels, PASS_LOG_CAPACITY_FRAMES),
            counters: ViewfinderCounters::default(),
            last_awb: None,
            failure: FailureSlot::default(),
        };
        work.warm_up()?;
        work.front.reset_state();
        Ok(work)
    }

    fn run_blocking_frame(
        &mut self,
        frame_index: u64,
        stream: StreamGeneration,
        awb_mode: FrontPassAwbMode,
    ) -> Result<(), String> {
        let cur_shift = self.front.prepare_temporal(&self.plan, frame_index, stream)?;
        let source = self.sources[(frame_index % self.sources.len() as u64) as usize];
        let mut inner_err: Option<String> = None;
        let front = &mut self.front;
        let video_isp = &mut self.video_isp;
        let summary_request = self.summary.request();
        let frame_summaries = self.summary.frame_summaries();
        let warp_grid = &self.warp_grid;
        let params = &self.params;
        let full_geometry = self.full_geometry;
        let plan = &self.plan;
        let display_color_space = self.config.display;
        run_one_shot_blocking(&self.context, |cmd| {
            source.record_acquire_for(&self.context, cmd, ConsumerStage::Compute);
            let res = front
                .record(
                    cmd,
                    &source,
                    params,
                    full_geometry,
                    plan,
                    awb_mode,
                    WARMUP_SLOT,
                    stream,
                    frame_index,
                    cur_shift,
                    frame_summaries,
                )
                .and_then(|cleaned| {
                    let target_extent = video_isp.target_extent();
                    let (cell_img, window) =
                        build_video_record_window(target_extent, cleaned, stream, plan.isp_geometry)?;
                    let warp_input = warp_grid.as_ref().map_or(VideoWarpInput::None, VideoWarpInput::Grid);
                    video_isp
                        .record_from_cleaned_mosaic_to_outputs(
                            cmd,
                            WARMUP_SLOT,
                            cell_img,
                            params,
                            display_color_space,
                            window,
                            warp_input,
                            VideoEncoderOutput::NotRequested,
                            summary_request,
                        )
                        .map_err(|e| e.to_string())
                });
            source.record_release_for(&self.context, cmd, ConsumerStage::Compute);
            if let Err(err) = res {
                inner_err = Some(err.clone());
                return Err(GpuError::InvalidState { what: err });
            }
            Ok(())
        })
        .map_err(|e| inner_err.unwrap_or_else(|| e.to_string()))?;
        self.front.collect_blocking(WARMUP_SLOT, &mut self.last_awb)?;
        self.video_isp.collect_slot(WARMUP_SLOT).map_err(|e| e.to_string())?;
        self.summary
            .collect_after_fence(&mut self.video_isp, &mut self.front, WARMUP_SLOT)?;
        // Сводки стадий шумодава — строго после `collect_raw_slot` (выше, в `collect_blocking`).
        self.summary
            .collect_denoise_after_raw_slot(&mut self.front, WARMUP_SLOT)?;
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

impl SaturationWorkload for VideoChainWork {
    fn record_frame(&mut self, recording: FrameRecording) -> Result<(), GpuError> {
        let slot = recording.slot().index();
        let slots = self.config.isp.frame_slots;
        if slot >= slots {
            return Err(self.failure.note(format!("слот {slot} >= {slots}")));
        }
        let frame_index = recording.frame_index();
        let cur_shift = self
            .front
            .prepare_temporal(&self.plan, frame_index, WINDOW_STREAM)
            .map_err(|e| self.failure.note(e))?;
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
        let target_extent = self.video_isp.target_extent();
        let res = self
            .front
            .record(
                cmd,
                &source,
                &self.params,
                self.full_geometry,
                &self.plan,
                awb_mode,
                slot,
                WINDOW_STREAM,
                frame_index,
                cur_shift,
                self.summary.frame_summaries(),
            )
            .and_then(|cleaned| {
                let (cell_img, window) =
                    build_video_record_window(target_extent, cleaned, WINDOW_STREAM, self.plan.isp_geometry)?;
                let warp_input = self
                    .warp_grid
                    .as_ref()
                    .map_or(VideoWarpInput::None, VideoWarpInput::Grid);
                self.video_isp
                    .record_from_cleaned_mosaic_to_outputs(
                        cmd,
                        slot,
                        cell_img,
                        &self.params,
                        self.config.display,
                        window,
                        warp_input,
                        VideoEncoderOutput::NotRequested,
                        self.summary.request(),
                    )
                    .map_err(|e| e.to_string())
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
        match self.video_isp.collect_slot(idx) {
            Ok(visp) => {
                // Сводка хвоста собирается после fence слота, как в продукте (чтение без ожиданий).
                if let Err(error) = self
                    .summary
                    .collect_after_fence(&mut self.video_isp, &mut self.front, idx)
                {
                    self.failure.note(error);
                }
                self.front.collect_measured(
                    idx,
                    visp,
                    &mut self.counters,
                    &mut self.last_awb,
                    &mut self.times,
                    &mut self.failure,
                );
                // Сводки стадий шумодава — строго ПОСЛЕ `collect_raw_slot` (его делает `collect_measured`).
                if let Err(error) = self.summary.collect_denoise_after_raw_slot(&mut self.front, idx) {
                    self.failure.note(error);
                }
            }
            Err(e) => {
                self.failure.note(e.to_string());
            }
        }
    }
}

impl BenchWork for VideoChainWork {
    fn workload(&mut self) -> &mut dyn SaturationWorkload {
        &mut *self
    }

    fn slots(&self) -> usize {
        self.config.isp.frame_slots
    }

    fn pass_times(&self) -> PassTimeSummary {
        self.times.summary()
    }

    fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
    }

    fn finish(&mut self) -> Result<(), String> {
        self.context.wait_idle().map_err(|e| e.to_string())?;
        self.front.reset_state();
        self.last_awb = None;
        let frames = match self.front {
            VideoChainFront::FrontPass { .. } => 1_u64,
            VideoChainFront::Fused { .. } => u64::from(DEFAULT_DIGEST_FRAMES),
        };
        for frame_index in 0..frames {
            let statistics_due =
                self.config.stages.contains(IspStage::AwbStatistics) && self.config.statistics_due(frame_index);
            let awb_mode = if statistics_due {
                FrontPassAwbMode::Compute
            } else {
                FrontPassAwbMode::Skip
            };
            self.run_blocking_frame(frame_index, DIGEST_STREAM, awb_mode)?;
        }
        // Итог прогона по сводкам стадий шумодава: близнецы обязательных стадий действительно работали.
        if let Err(error) = self.summary.verify_denoise_after_run() {
            self.failure.note(error);
        }
        Ok(())
    }

    fn output_digest(&mut self) -> Result<WorkloadDigest, String> {
        let img = self.video_isp.output_image();
        let digest =
            digest_storage_image(img.storage_image(), img.current_use(), img.extent()).map_err(|e| e.to_string())?;
        let mut parts = vec![DigestPart {
            label: IMAGE_PART_LABEL,
            digest,
        }];
        if let Some(stats) = &self.last_awb {
            let words: Vec<u32> = stats
                .tiles()
                .iter()
                .flat_map(|t| [t.sum_r, t.sum_g, t.sum_b, t.used_cells, t.saturated_cells])
                .collect();
            parts.push(DigestPart {
                label: AWB_STATISTICS_PART_LABEL,
                digest: digest_counts(&words),
            });
        }
        self.front.push_history_digest_parts(&mut parts)?;
        Ok(WorkloadDigest::from_parts(parts))
    }

    fn output_pixels(&mut self) -> Result<Option<OutputPixels>, String> {
        let img = self.video_isp.output_image();
        read_storage_image_pixels(img.storage_image(), img.current_use(), img.extent())
            .map(Some)
            .map_err(|e| e.to_string())
    }

    fn digest_note(&self) -> Option<String> {
        let front_note = match self.front {
            VideoChainFront::FrontPass { .. } => self.counters.last_frame_had_statistics.map(|had| {
                if had {
                    "last_frame=awb_statistics".to_owned()
                } else {
                    "last_frame=no_awb_statistics".to_owned()
                }
            }),
            VideoChainFront::Fused { .. } => Some(format!("digest_after_reset_frames={DEFAULT_DIGEST_FRAMES}")),
        };
        match (front_note, self.summary.digest_note()) {
            (Some(front), Some(summary)) => Some(format!("{front};{summary}")),
            (note, None) => note,
            (None, summary) => summary,
        }
    }

    fn extras(&self) -> WorkloadExtras {
        let mut memory = GpuMemoryReport::default();
        memory.push("raw_frames", self.raw_gpu_bytes);
        self.front.push_memory_parts(&mut memory);
        memory.push("video_fast_isp", self.video_isp.gpu_memory_bytes());
        WorkloadExtras {
            gpu_memory: Some(memory),
            ..WorkloadExtras::default()
        }
    }
}

impl GpuWorkloadExecutor {
    /// Собирает работу `video_chain_16b` / `video_lut_parity` (`16b`): единая видеоцепочка
    /// `VideoCrop → FrontPass/FusedDenoiser → VideoFastIsp`.
    pub(super) fn build_video_chain_16b(
        &self,
        grid: VideoChainBenchGrid,
        stab_margin_cells: (u32, u32),
        denoise: VideoChainBenchDenoise,
        tone_base: VideoChainBenchToneBase,
        color_mode: VideoChainBenchColorMode,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        self.build_video_chain_inner(
            grid,
            stab_margin_cells,
            denoise,
            tone_base,
            color_mode,
            VideoChainBenchWarp::Off,
            BenchSummaryPlan::OFF,
            scene,
        )
    }

    /// Собирает работу `video_stab_07` (`07`): видеоцепочка с GPU-варпом стабилизации `WarpGrid`.
    pub(super) fn build_video_stab_07(
        &self,
        grid: VideoChainBenchGrid,
        denoise: VideoChainBenchDenoise,
        tone_base: VideoChainBenchToneBase,
        color_mode: VideoChainBenchColorMode,
        warp: VideoChainBenchWarp,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        // Запас старых строк группы `video_stab_07` (поле «на глаз», как до пакета `P1` сессии `11a`); продуктовые
        // строки запаса не просят: их поле выводит `VideoProcessingArea`.
        let stab_margin_cells = match warp {
            VideoChainBenchWarp::Off => (0, 0),
            _ if product_field_request(warp).is_some() => (0, 0),
            VideoChainBenchWarp::LegacyProductOff => LEGACY_OFF_STAB_MARGIN_CELLS,
            _ => LEGACY_ACTIVE_STAB_MARGIN_CELLS,
        };
        self.build_video_chain_inner(
            grid,
            stab_margin_cells,
            denoise,
            tone_base,
            color_mode,
            warp,
            BenchSummaryPlan::OFF,
            scene,
        )
    }

    /// Собирает работу `shader_summary_cost` (flight-recorder 01a): видеоцепочка `16b` без запаса стабилизации и варпа с
    /// выбранным режимом сводки хвоста.
    pub(super) fn build_video_chain_summary(
        &self,
        grid: VideoChainBenchGrid,
        denoise: VideoChainBenchDenoise,
        summary: BenchSummaryPlan,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        self.build_video_chain_inner(
            grid,
            (0, 0),
            denoise,
            VideoChainBenchToneBase::Agx,
            VideoChainBenchColorMode::DualLut65,
            VideoChainBenchWarp::Off,
            summary,
            scene,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "единый конструктор работ видеоцепочки 16b и video_stab_07"
    )]
    fn build_video_chain_inner(
        &self,
        grid: VideoChainBenchGrid,
        stab_margin_cells: (u32, u32),
        denoise: VideoChainBenchDenoise,
        tone_base: VideoChainBenchToneBase,
        color_mode: VideoChainBenchColorMode,
        warp: VideoChainBenchWarp,
        summary: BenchSummaryPlan,
        scene: SceneOverride,
    ) -> Result<Box<dyn BenchWork>, BuildError> {
        let params = self
            .inputs
            .params_with_tone_model(PipelineKind::Viewfinder, tone_model_for(tone_base))?;
        let mut config = viewfinder_variant::configure(ViewfinderVariant::Product, self.viewfinder_config());
        scene.apply_to(&mut config.content);
        let work = VideoChainWork::new(
            &self.context,
            config,
            params,
            grid,
            stab_margin_cells,
            denoise,
            color_mode,
            warp,
            summary,
            scene,
        )
        .map_err(build_err)?;
        Ok(Box::new(work))
    }
}
