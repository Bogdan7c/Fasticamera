//! Быстрый видео-конвейер ISP `16b` (`CleanedCellImage → Hamilton–Adams 5×5 + LogShaper 65³ DualCenterCorner`).
//!
//! Читает очищенную ячейковую мозаику `RGBA16F` (`FusedDenoiser` или `ViewfinderFrontPass`) без промежуточных
//! плоскостей `f32` и без повторного прогона шумодава/демозаика: один полноразмерный выход [`VideoOutputImage`]
//! питает и видеокодер, и уменьшенное превью экрана.

pub mod config;
pub mod output_image;
mod tail_pass;

use ash::vk;
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::lens_shading::CropInValidArea;
use isp_model::output::OutputRendering;
use isp_model::params::IspParams;

pub use self::config::{
    VideoFastIspConfig, VideoPassTimes, VideoRecordReport, VideoRecordWindow, VideoTailColorMode, VideoTimingCollect,
};
pub use self::output_image::VideoOutputImage;
use self::tail_pass::VideoTailPass;
use crate::frame_style::{FrameStyleBuffers, check_style_fits};
use crate::lens_shading_map::LensShadingMapBuffer;
use crate::normalized_plane::CleanedCellImage;
use crate::quality::QualityError;
use crate::quality::fast_video::ColorLutCache;
use crate::quality::frame_params::{
    FRAME_PARAMETERS_BYTES, OutputWindowOrigin, check_video_supported, frame_parameter_bytes_for_video,
};
use crate::quality::stages::OutputUniforms;
use crate::quality::tuning::{HeadroomTuning, LutGridSize, LutWhiteScheme, OutputToneModel};

const POINT_START: usize = 0;
const POINT_AFTER_BAKE: usize = 1;
const POINT_AFTER_TAIL: usize = 2;
const TIMESTAMP_LABELS: [&str; 3] = ["video_start", "lut_bake", "video_tail"];

/// Вычислительный видео-ISP (`16b`): запекание/кэш 3D-LUT и слитый проход по ячейкам `2×2`.
pub struct VideoFastIsp {
    config: VideoFastIspConfig,
    lut_cache: Option<ColorLutCache>,
    tail_pass: VideoTailPass,
    output_image: VideoOutputImage,
    frame_buffers: Vec<HostBuffer>,
    style_buffers: Vec<FrameStyleBuffers>,
    lens_shading_maps: Vec<LensShadingMapBuffer>,
    timestamps: GpuTimestamps,
    recorded_slots: Vec<bool>,
    lut_baked_slots: Vec<bool>,
    next_frame_number: u64,
}

impl std::fmt::Debug for VideoFastIsp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VideoFastIsp")
            .field("target_extent", &self.config.target_extent)
            .field("color_mode", &self.config.color_mode)
            .field("gpu_memory_bytes", &self.gpu_memory_bytes())
            .finish()
    }
}

impl VideoFastIsp {
    /// Создаёт видео-ISP и заранее компилирует все 4 варианта основ тона (`0` компиляций в кадре).
    pub fn new(context: &GpuContext, config: &VideoFastIspConfig) -> Result<Self, QualityError> {
        config.validate()?;
        let slots = config.frame_slots;
        let lut_cache = match config.color_mode {
            VideoTailColorMode::DualLut65 => Some(ColorLutCache::new(
                context,
                slots,
                LutGridSize::Grid65.size(),
                LutWhiteScheme::DualCenterCorner,
                HeadroomTuning {
                    output_tone_model: OutputToneModel::Dynamic,
                    ..HeadroomTuning::PRODUCT
                },
            )?),
            VideoTailColorMode::Exact => None,
        };
        let tail_pass = VideoTailPass::new(context, slots, config.color_mode)?;
        let output_image = VideoOutputImage::new(context, config.target_extent, config.format_policy)?;
        let mut frame_buffers = Vec::with_capacity(slots);
        let mut style_buffers = Vec::with_capacity(slots);
        let mut lens_shading_maps = Vec::with_capacity(slots);
        for _ in 0..slots {
            frame_buffers.push(HostBuffer::new(
                context,
                FRAME_PARAMETERS_BYTES,
                HostBufferUsage::UniformParameters,
            )?);
            style_buffers.push(FrameStyleBuffers::new(context, config.look_lut_limits)?);
            lens_shading_maps.push(LensShadingMapBuffer::new(context, config.lens_shading_limits)?);
        }
        let timestamps = GpuTimestamps::new(context, slots, &TIMESTAMP_LABELS)?;
        Ok(Self {
            config: *config,
            lut_cache,
            tail_pass,
            output_image,
            frame_buffers,
            style_buffers,
            lens_shading_maps,
            timestamps,
            recorded_slots: vec![false; slots],
            lut_baked_slots: vec![false; slots],
            next_frame_number: 1,
        })
    }

    /// Целевой размер выходной картинки.
    pub fn target_extent(&self) -> vk::Extent2D {
        self.config.target_extent
    }

    /// Текущее выходное изображение для кодера, превью и подложки стекла.
    pub fn output_image(&self) -> &VideoOutputImage {
        &self.output_image
    }

    /// Память GPU, удерживаемая выходной картинкой и 3D-LUT (без промежуточных плоскостей `f32`).
    pub fn gpu_memory_bytes(&self) -> u64 {
        self.output_image.size_bytes() + self.lut_cache.as_ref().map_or(0, ColorLutCache::gpu_bytes)
    }

    /// Оповещает о прохождении fence слота и забирает времена GPU (если слот записывался).
    pub fn collect_slot(&mut self, frame_slot: usize) -> Result<VideoTimingCollect, QualityError> {
        if frame_slot >= self.config.frame_slots {
            return Err(QualityError::InvalidConfig {
                what: format!(
                    "video_fast_isp: индекс слота {frame_slot} >= {}",
                    self.config.frame_slots
                ),
            });
        }
        if let Some(cache) = &self.lut_cache {
            cache.release_slot_after_fence(frame_slot)?;
        }
        self.tail_pass.release_slot_after_fence(frame_slot)?;
        if !self.recorded_slots[frame_slot] {
            return Ok(VideoTimingCollect::NotRecorded);
        }
        self.recorded_slots[frame_slot] = false;
        let baked_in_slot = self.lut_baked_slots[frame_slot];
        self.lut_baked_slots[frame_slot] = false;
        match self.timestamps.try_collect(frame_slot)? {
            TimestampCollect::NotReady => Ok(VideoTimingCollect::NotReady),
            TimestampCollect::NothingRecorded => Ok(VideoTimingCollect::NotRecorded),
            TimestampCollect::Unsupported => Ok(VideoTimingCollect::Ready(VideoPassTimes {
                lut_bake_ms: 0.0,
                tail_ms: 0.0,
                total_ms: 0.0,
            })),
            TimestampCollect::Ready(spans) => {
                let ns_of = |label: &str| -> f64 {
                    spans
                        .spans
                        .iter()
                        .find(|s| s.to == label)
                        .map_or(0.0, |s| s.duration_ns as f64 / 1_000_000.0)
                };
                let lut_bake_ms = if baked_in_slot { ns_of("lut_bake") } else { 0.0 };
                let tail_ms = ns_of("video_tail");
                let total_ms = spans.total_ns as f64 / 1_000_000.0;
                Ok(VideoTimingCollect::Ready(VideoPassTimes {
                    lut_bake_ms,
                    tail_ms,
                    total_ms,
                }))
            }
        }
    }

    /// Откатывает состояние кэша LUT и раскладки выхода, если записанный командный буфер слота не был отправлен в очередь.
    pub fn note_frame_not_submitted(&mut self, frame_slot: usize) {
        if let Some(slot_recorded) = self.recorded_slots.get_mut(frame_slot) {
            *slot_recorded = false;
        }
        self.output_image.reset_use();
        if let Some(baked) = self.lut_baked_slots.get_mut(frame_slot)
            && *baked
        {
            *baked = false;
            if let Some(cache) = &mut self.lut_cache {
                cache.invalidate();
            }
        }
    }

    /// Записывает проход видео-ISP из `cleaned_cell` (должна быть в `SHADER_READ_ONLY_OPTIMAL`) в [`Self::output_image`].
    pub fn record_from_cleaned_mosaic(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        cleaned_cell: CleanedCellImage<'_>,
        params: &IspParams,
        display_color_space: DisplayColorSpace,
        window: VideoRecordWindow,
    ) -> Result<VideoRecordReport, QualityError> {
        if frame_slot >= self.config.frame_slots {
            return Err(QualityError::InvalidConfig {
                what: format!(
                    "video_fast_isp: индекс слота {frame_slot} >= {}",
                    self.config.frame_slots
                ),
            });
        }
        check_video_supported(params)?;
        check_style_fits(params, self.config.look_lut_limits)?;
        cleaned_cell.check_layout().map_err(|e| QualityError::InvalidInput {
            what: format!("cleaned_cell: {e}"),
        })?;
        window.validate(self.config.target_extent, cleaned_cell)?;

        let cleaned_cells = CleanedCellImage::cell_extent(cleaned_cell.mosaic_extent());
        let output_origin = OutputWindowOrigin {
            left: u32::try_from(window.output_origin_in_valid.x).unwrap_or(0),
            top: u32::try_from(window.output_origin_in_valid.y).unwrap_or(0),
        };
        let frame_bytes = frame_parameter_bytes_for_video(params, output_origin, cleaned_cells);
        self.frame_buffers[frame_slot].write_bytes(0, &frame_bytes)?;
        self.style_buffers[frame_slot].prepare(params)?;
        self.lens_shading_maps[frame_slot].prepare(&params.lens_shading, window.valid_area_size)?;

        let frame_binding = self.frame_buffers[frame_slot].binding();
        let style = self.style_buffers[frame_slot].bindings();
        let lens_shading_binding = self.lens_shading_maps[frame_slot].binding();
        let uniforms = OutputUniforms {
            frame_parameters: frame_binding,
            style,
            lens_shading_map: lens_shading_binding,
        };
        let active_crop =
            CropInValidArea::at(output_origin.left, output_origin.top, window.valid_area_size).map_err(|e| {
                QualityError::InvalidInput {
                    what: format!("video_fast_isp crop: {e}"),
                }
            })?;
        let pending_bake = if params.output_profile.rendering() == OutputRendering::SceneLog {
            None
        } else {
            match &mut self.lut_cache {
                Some(cache) => cache.prepare_if_dirty_for_crop(
                    frame_slot,
                    params,
                    active_crop,
                    self.config.target_extent,
                    &frame_bytes,
                    uniforms,
                )?,
                None => None,
            }
        };
        let baked_lut = pending_bake.is_some();
        // На первом кадре и при смене стиля `cache.record_bake` обновит шейпер/диапазон белого ПОСЛЕ `prepare_and_check`,
        // поэтому сразу передаём новые значения из `pending_bake`, чтобы push-константы кадра 0 не оставались устаревшими.
        let effective_lut_params = pending_bake
            .as_ref()
            .map(|pending| (pending.shaper(), pending.white_range()))
            .or_else(|| {
                self.lut_cache
                    .as_ref()
                    .map(|cache| (cache.shaper(), cache.white_range()))
            });

        let push = self.tail_pass.prepare_and_check(
            frame_slot,
            params,
            cleaned_cell,
            self.output_image.storage_image().storage_binding(),
            frame_binding,
            style,
            lens_shading_binding,
            self.lut_cache.as_ref(),
            effective_lut_params,
            self.config.target_extent,
            window.cell_crop_offset,
        )?;

        self.timestamps.record_reset(command_buffer, frame_slot)?;
        self.timestamps
            .record_point(command_buffer, frame_slot, POINT_START, TimestampStage::AllCommandsDone)?;

        if let (Some(cache), Some(pending)) = (&mut self.lut_cache, pending_bake) {
            cache.record_bake(command_buffer, frame_slot, pending)?;
        }
        self.timestamps.record_point(
            command_buffer,
            frame_slot,
            POINT_AFTER_BAKE,
            TimestampStage::ComputeShaderDone,
        )?;

        self.output_image
            .storage_image()
            .record_prepare_for_compute_write(command_buffer, self.output_image.current_use());
        self.tail_pass.record(command_buffer, frame_slot, params, &push)?;
        self.output_image
            .storage_image()
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Fragment);
        self.timestamps.record_point(
            command_buffer,
            frame_slot,
            POINT_AFTER_TAIL,
            TimestampStage::ComputeShaderDone,
        )?;

        let frame_number = BackdropFrameNumber(self.next_frame_number);
        self.next_frame_number = self.next_frame_number.saturating_add(1);
        self.output_image.mark_written(
            frame_number,
            display_color_space,
            StorageImagePreviousUse::SampledRead(ConsumerStage::Fragment),
        );
        self.recorded_slots[frame_slot] = true;
        self.lut_baked_slots[frame_slot] = baked_lut;
        Ok(VideoRecordReport { baked_lut })
    }
}
