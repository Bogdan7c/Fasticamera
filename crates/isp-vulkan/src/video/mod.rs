//! Быстрый видео-конвейер ISP `16b` (`CleanedCellImage → Hamilton–Adams 5×5 + LogShaper 65³ DualCenterCorner`).
//!
//! Читает очищенную ячейковую мозаику `RGBA16F` (`FusedDenoiser` или `ViewfinderFrontPass`) без промежуточных
//! плоскостей `f32` и без повторного прогона шумодава/демозаика: один полноразмерный выход [`VideoOutputImage`]
//! питает и видеокодер, и уменьшенное превью экрана.

pub mod config;
pub mod output_image;
mod placement;
mod tail_output;
mod tail_pass;
mod tail_passes;
mod tail_summary;
mod tail_summary_fields;
pub mod warp;
mod warp_still;

use ash::vk;
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::host_buffer::{HostBuffer, HostBufferUsage};
use gpu_vulkan::storage_image::{StorageImage, StorageImagePreviousUse};
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::lens_shading::CropInValidArea;
use isp_model::output::OutputRendering;
use isp_model::params::IspParams;

use self::config::WarpWindowMode;
pub use self::config::{
    VideoEncoderOutput, VideoEncoderWriteSupport, VideoFastIspConfig, VideoPassTimes, VideoPictureWritten,
    VideoPreviewScale, VideoRecordReport, VideoRecordWindow, VideoTailColorMode, VideoTimingCollect,
};
pub use self::output_image::VideoOutputImage;
pub use self::placement::{DirectEncoderWrite, EncoderPlacement, FullPictureRequest, PlacementTurn};
use self::tail_output::{TailExtraBindings, TailPassFlavor};
use self::tail_passes::{TailOutputChoice, VideoTailPasses};
pub use self::tail_summary::{
    TailSummary, TailSummaryCollect, TailSummaryInfo, TailSummaryUnit, TailSummaryVariant, WarpSummaryState,
};
use self::tail_summary::{TailSummaryFrame, TailSummaryStage, WarpSummaryInputs};
pub use self::tail_summary_fields::{
    EDGE_MARGIN_CAP_Q4, EDGE_OVERRUN_CAP_Q4, STILL_SHIFT_MAX_CAP_Q4, STILL_SHIFT_SUM_CAP_Q4,
    VIDEO_TAIL_RECORD_SHADER_FIELDS, VIDEO_TAIL_SUMMARY_FIELD_NAMES, VIDEO_WARP_RECORD_SHADER_FIELDS,
    VIDEO_WARP_SUMMARY_FIELD_NAMES,
};
use self::warp::WarpGridBuffer;
pub use self::warp::{MAX_WARP_GRID_NODES, VideoWarpGrid, VideoWarpInput};
pub use self::warp_still::WarpStillReference;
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
    /// Контекст нужен барьерам записи в картинку кодера (её раскладкой владеет не [`VideoOutputImage`]).
    context: GpuContext,
    config: VideoFastIspConfig,
    lut_cache: Option<ColorLutCache>,
    tail_pass: VideoTailPasses,
    /// Двойники хвоста со сводкой и буферы сводки: `None`, пока их не запросили (`ensure_tail_summary`).
    tail_summary: Option<TailSummaryStage>,
    output_image: VideoOutputImage,
    /// Вдвое меньшее превью для экрана: есть только при [`VideoEncoderWriteSupport::DirectWithHalfPreview`].
    half_preview: Option<VideoOutputImage>,
    /// Какую картинку писал последний записанный шаг слота (откат не принятого сабмита сбрасывает только её).
    slot_wrote_half_preview: Vec<bool>,
    frame_buffers: Vec<HostBuffer>,
    style_buffers: Vec<FrameStyleBuffers>,
    lens_shading_maps: Vec<LensShadingMapBuffer>,
    warp_buffers: Vec<WarpGridBuffer>,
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
        let tail_pass = VideoTailPasses::new(
            context,
            slots,
            config.color_mode,
            config.encoder_write,
            TailPassFlavor::Plain,
        )?;
        let output_image = VideoOutputImage::new(context, config.target_extent, config.format_policy)?;
        let half_preview = match config.encoder_write.direct_preview() {
            Some(VideoPreviewScale::Half) => Some(VideoOutputImage::new(
                context,
                vk::Extent2D {
                    width: config.target_extent.width / 2,
                    height: config.target_extent.height / 2,
                },
                config.format_policy,
            )?),
            Some(VideoPreviewScale::Full) | None => None,
        };
        let mut frame_buffers = Vec::with_capacity(slots);
        let mut style_buffers = Vec::with_capacity(slots);
        let mut lens_shading_maps = Vec::with_capacity(slots);
        let mut warp_buffers = Vec::with_capacity(slots);
        for _ in 0..slots {
            frame_buffers.push(HostBuffer::new(
                context,
                FRAME_PARAMETERS_BYTES,
                HostBufferUsage::UniformParameters,
            )?);
            style_buffers.push(FrameStyleBuffers::new(context, config.look_lut_limits)?);
            lens_shading_maps.push(LensShadingMapBuffer::new(context, config.lens_shading_limits)?);
            warp_buffers.push(WarpGridBuffer::new(context)?);
        }
        let timestamps = GpuTimestamps::new(context, slots, &TIMESTAMP_LABELS)?;
        Ok(Self {
            context: context.clone(),
            config: *config,
            lut_cache,
            tail_pass,
            tail_summary: None,
            output_image,
            half_preview,
            slot_wrote_half_preview: vec![false; slots],
            frame_buffers,
            style_buffers,
            lens_shading_maps,
            warp_buffers,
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

    /// Собраны ли пайплайны прямой записи в картинку кодера ([`VideoEncoderOutput::DirectImage`]).
    pub fn supports_direct_encoder_write(&self) -> bool {
        self.tail_pass.has_direct_variant()
    }

    /// Текущее выходное изображение для кодера, превью и подложки стекла.
    pub fn output_image(&self) -> &VideoOutputImage {
        &self.output_image
    }

    /// Вдвое меньшее превью («картинка для показа» прямых шагов с половинным превью); `None` — такого превью нет.
    pub fn half_preview_image(&self) -> Option<&VideoOutputImage> {
        self.half_preview.as_ref()
    }

    /// Копирует вдвое меньшее превью в `destination` (как [`Self::record_output_copy_to`], но для превью): им
    /// пользуется хранитель показанного кадра, когда последний кадр записан прямым шагом без полной картинки.
    pub fn record_half_preview_copy_to(
        &mut self,
        command_buffer: vk::CommandBuffer,
        destination: &StorageImage,
        destination_previous: StorageImagePreviousUse,
        destination_reader: ConsumerStage,
    ) -> Result<(), GpuError> {
        let Some(preview) = self.half_preview.as_ref() else {
            return Err(GpuError::InvalidArgument {
                what: "у видео-ISP нет половинного превью: копировать нечего".to_owned(),
            });
        };
        let source_previous = preview.current_use();
        if source_previous == StorageImagePreviousUse::NotUsedYet {
            return Err(GpuError::InvalidArgument {
                what: "половинное превью видео-ISP ещё не записано: копировать нечего".to_owned(),
            });
        }
        let storage = preview.storage_image();
        storage.record_copy_to(
            command_buffer,
            source_previous,
            destination,
            destination_previous,
            destination_reader,
        )?;
        storage.record_transfer_read_to_sampled_read(command_buffer, ConsumerStage::Fragment);
        Ok(())
    }

    /// Копирует готовый выход в `destination` (например, в кольцо кадров второй камеры `Dual-Cam`, где выход должен
    /// дожить до своего кадра задней камеры после look-ahead) и сразу возвращает выход в раскладку чтения: для
    /// кодера, превью и следующей записи картинка выглядит так, будто её только прочитал компоновщик.
    ///
    /// `destination` после копии — в раскладке чтения стадией `destination_reader`; слежение за его прошлым
    /// использованием ведёт вызывающий. Выход ещё не записывался — `InvalidArgument` (копировать нечего).
    pub fn record_output_copy_to(
        &mut self,
        command_buffer: vk::CommandBuffer,
        destination: &StorageImage,
        destination_previous: StorageImagePreviousUse,
        destination_reader: ConsumerStage,
    ) -> Result<(), GpuError> {
        let source_previous = self.output_image.current_use();
        if source_previous == StorageImagePreviousUse::NotUsedYet {
            return Err(GpuError::InvalidArgument {
                what: "выход видео-ISP ещё не записан: копировать нечего".to_owned(),
            });
        }
        let storage = self.output_image.storage_image();
        storage.record_copy_to(
            command_buffer,
            source_previous,
            destination,
            destination_previous,
            destination_reader,
        )?;
        // Выход возвращается к тому же читателю, что и после обычной записи (компоновщик — фрагмент).
        storage.record_transfer_read_to_sampled_read(command_buffer, ConsumerStage::Fragment);
        Ok(())
    }

    /// Память GPU, удерживаемая выходной картинкой и 3D-LUT (без промежуточных плоскостей `f32`).
    pub fn gpu_memory_bytes(&self) -> u64 {
        self.output_image.size_bytes()
            + self.half_preview.as_ref().map_or(0, VideoOutputImage::size_bytes)
            + self.lut_cache.as_ref().map_or(0, ColorLutCache::gpu_bytes)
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
        if let Some(summary) = &self.tail_summary {
            summary.release_slot_after_fence(frame_slot)?;
        }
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
        // Ожидающая сводка не отправленного кадра не должна достаться следующему кадру слота.
        if let Some(summary) = self.tail_summary.as_mut()
            && let Err(error) = summary.discard_pending(frame_slot)
        {
            tracing::warn!(frame_slot, %error, "не удалось снять ожидающую сводку хвоста не отправленного кадра");
        }
        // Сбрасывается раскладка только той картинки, которую писал этот шаг: вторая хранит прошлый кадр нетронутым.
        let wrote_half = self.slot_wrote_half_preview.get(frame_slot).copied().unwrap_or(false);
        match self.half_preview.as_mut() {
            Some(preview) if wrote_half => preview.reset_use(),
            _ => self.output_image.reset_use(),
        }
        if let Some(baked) = self.lut_baked_slots.get_mut(frame_slot)
            && *baked
        {
            *baked = false;
            if let Some(cache) = &mut self.lut_cache {
                cache.invalidate();
            }
        }
    }

    /// Записывает проход видео-ISP из `cleaned_cell` (должна быть в `SHADER_READ_ONLY_OPTIMAL`) в [`Self::output_image`]
    /// без геометрического варпа.
    pub fn record_from_cleaned_mosaic(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        cleaned_cell: CleanedCellImage<'_>,
        params: &IspParams,
        display_color_space: DisplayColorSpace,
        window: VideoRecordWindow,
    ) -> Result<VideoRecordReport, QualityError> {
        self.record_from_cleaned_mosaic_with_warp(
            command_buffer,
            frame_slot,
            cleaned_cell,
            params,
            display_color_space,
            window,
            VideoWarpInput::None,
        )
    }

    /// Записывает проход видео-ISP из `cleaned_cell` в [`Self::output_image`] с опциональным
    /// стабилизационным варпом [`VideoWarpInput`] в том же compute-проходе.
    #[expect(
        clippy::too_many_arguments,
        reason = "полная запись видео-ISP кадра с опциональным варпом"
    )]
    pub fn record_from_cleaned_mosaic_with_warp(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        cleaned_cell: CleanedCellImage<'_>,
        params: &IspParams,
        display_color_space: DisplayColorSpace,
        window: VideoRecordWindow,
        warp: VideoWarpInput<'_>,
    ) -> Result<VideoRecordReport, QualityError> {
        self.record_from_cleaned_mosaic_to_outputs(
            command_buffer,
            frame_slot,
            cleaned_cell,
            params,
            display_color_space,
            window,
            warp,
            VideoEncoderOutput::NotRequested,
            TailSummary::Off,
        )
    }

    /// То же, что [`Self::record_from_cleaned_mosaic_with_warp`], но готовый кадр этого же прохода дополнительно
    /// пишется в картинку кодера ([`VideoEncoderOutput::DirectImage`]): без отдельного прохода переноса 4K-кадра.
    /// Какая картинка цепочки пишется, зависит от варианта прямой записи: при [`VideoEncoderWriteSupport::Direct`]
    /// пишется собственная полноразмерная картинка (её читают экран, фото, дубль кадра и заполнители), при
    /// [`VideoEncoderWriteSupport::DirectWithHalfPreview`] — только вдвое меньшее превью (`VideoRecordReport::written`
    /// сообщает, какая именно); без картинки кодера (`NotRequested`) всегда пишется собственная.
    ///
    /// `tail_summary` — сводка хвоста этого кадра ([`TailSummary`]): `Off` — ровно прежний путь и прежние пайплайны;
    /// остальное требует заранее построенных двойников ([`Self::ensure_tail_summary`]). Результат собирает
    /// [`Self::collect_tail_summary`] после fence слота.
    #[expect(
        clippy::too_many_arguments,
        reason = "полная запись видео-ISP кадра с опциональным варпом и выходом в картинку кодера"
    )]
    pub fn record_from_cleaned_mosaic_to_outputs(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        cleaned_cell: CleanedCellImage<'_>,
        params: &IspParams,
        display_color_space: DisplayColorSpace,
        window: VideoRecordWindow,
        warp: VideoWarpInput<'_>,
        encoder_output: VideoEncoderOutput,
        tail_summary: TailSummary,
    ) -> Result<VideoRecordReport, QualityError> {
        if frame_slot >= self.config.frame_slots {
            return Err(QualityError::InvalidConfig {
                what: format!(
                    "video_fast_isp: индекс слота {frame_slot} >= {}",
                    self.config.frame_slots
                ),
            });
        }
        let (tail_output, encoder_write) = match encoder_output {
            VideoEncoderOutput::NotRequested => (TailOutputChoice::PreviewOnly, None),
            VideoEncoderOutput::DirectImage(write) => {
                if !self.tail_pass.has_direct_variant() {
                    return Err(QualityError::InvalidConfig {
                        what:
                            "video_fast_isp: запись в картинку кодера запрошена, но пайплайны прямой записи не собраны"
                                .to_owned(),
                    });
                }
                // Полная собственная картинка при половинном превью — отдельный набор пайплайнов; при полном превью
                // собственная картинка и так пишется основным набором.
                let full_picture_variant =
                    write.full_picture == FullPictureRequest::Requested && self.half_preview.is_some();
                if full_picture_variant && !self.tail_pass.has_full_picture_variant() {
                    return Err(QualityError::InvalidConfig {
                        what:
                            "video_fast_isp: полноразмерная картинка прямого шага запрошена, но её пайплайны не собраны"
                                .to_owned(),
                    });
                }
                let window = write.image.extent();
                // Окно кодера — часть выхода цепочки (при тождественном размещении — весь выход).
                write.placement.check_window_fits(window, self.config.target_extent)?;
                if write.duplicate.is_some_and(|duplicate| duplicate.extent() != window) {
                    return Err(QualityError::InvalidInput {
                        what: "video_fast_isp: картинка дубля кодера другого размера, чем основная".to_owned(),
                    });
                }
                let choice = if full_picture_variant {
                    TailOutputChoice::FullPictureAndEncoderImage
                } else {
                    TailOutputChoice::PreviewAndEncoderImage
                };
                (choice, Some(write))
            }
        };
        check_video_supported(params)?;
        check_style_fits(params, self.config.look_lut_limits)?;
        cleaned_cell.check_layout().map_err(|e| QualityError::InvalidInput {
            what: format!("cleaned_cell: {e}"),
        })?;
        let warp_mode = match warp {
            VideoWarpInput::None => WarpWindowMode::Unwarped,
            VideoWarpInput::Grid(_) => WarpWindowMode::Warped,
        };
        window.validate(self.config.target_extent, cleaned_cell, warp_mode)?;
        // Что кадр делает со сводкой, решается и проверяется ДО любой записи команд и записи в буферы.
        let summary_frame = tail_summary::plan_frame(
            self.tail_summary.as_ref(),
            tail_summary,
            self.config.color_mode,
            params,
            warp_mode,
            self.config.target_extent,
        )?;
        if let (TailSummaryFrame::Plain, Some(stage)) = (&summary_frame, self.tail_summary.as_mut()) {
            // Кадр без сводки: несобранная сводка прошлого кадра слота не должна дожить до следующей сборки.
            stage.discard_pending(frame_slot)?;
        }

        let cleaned_cells = CleanedCellImage::cell_extent(cleaned_cell.mosaic_extent());
        let output_origin = OutputWindowOrigin {
            left: u32::try_from(window.output_origin_in_valid.x).unwrap_or(0),
            top: u32::try_from(window.output_origin_in_valid.y).unwrap_or(0),
        };
        // Размещение окна и признак дубля идут в шейдер словом блока параметров (у обычного варианта оно нулевое).
        let placement_word = encoder_write.map_or(0, |write| write.placement_word().0);
        let frame_bytes = frame_parameter_bytes_for_video(params, output_origin, cleaned_cells, placement_word);
        self.frame_buffers[frame_slot].write_bytes(0, &frame_bytes)?;
        self.style_buffers[frame_slot].prepare(params)?;
        self.lens_shading_maps[frame_slot].prepare(&params.lens_shading, window.valid_area_size)?;

        let warp_binding = match warp {
            VideoWarpInput::None => None,
            VideoWarpInput::Grid(grid) => {
                let active_cells = WarpGridBuffer::check_cell_image(cleaned_cell)?;
                self.warp_buffers[frame_slot].prepare(
                    grid,
                    window.valid_area_size,
                    cleaned_cell.origin_in_valid_area(),
                    active_cells,
                    cleaned_cell.plane_mapping(),
                )?;
                Some(self.warp_buffers[frame_slot].binding())
            }
        };

        let frame_binding = self.frame_buffers[frame_slot].binding();
        let style = self.style_buffers[frame_slot].bindings();
        let lens_shading_binding = self.lens_shading_maps[frame_slot].binding();
        let uniforms = OutputUniforms {
            frame_parameters: frame_binding,
            style,
            lens_shading_map: lens_shading_binding,
        };
        let (active_crop, lut_extent) = if warp_mode == WarpWindowMode::Warped {
            // При активной стабилизации окно поворачивается по всему полю сенсора: строим LUT
            // по всей полезной области, чтобы поворот не вызывал перепекание 3D-LUT каждый кадр.
            (
                CropInValidArea::whole(window.valid_area_size),
                vk::Extent2D {
                    width: window.valid_area_size.width,
                    height: window.valid_area_size.height,
                },
            )
        } else {
            let crop =
                CropInValidArea::at(output_origin.left, output_origin.top, window.valid_area_size).map_err(|e| {
                    QualityError::InvalidInput {
                        what: format!("video_fast_isp crop: {e}"),
                    }
                })?;
            (crop, self.config.target_extent)
        };
        let pending_bake = if params.output_profile.rendering() == OutputRendering::SceneLog {
            None
        } else {
            match &mut self.lut_cache {
                Some(cache) => cache.prepare_if_dirty_for_crop(
                    frame_slot,
                    params,
                    active_crop,
                    lut_extent,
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

        // Прямой шаг с половинным превью пишет в превью, а собственная полноразмерная картинка остаётся нетронутой.
        let writes_half_preview =
            tail_output == TailOutputChoice::PreviewAndEncoderImage && self.half_preview.is_some();
        let output_binding = match (&self.half_preview, writes_half_preview) {
            (Some(preview), true) => preview.storage_image().storage_binding(),
            _ => self.output_image.storage_image().storage_binding(),
        };
        let summary_binding = match (&summary_frame, self.tail_summary.as_ref()) {
            (TailSummaryFrame::Twin { .. }, Some(stage)) => Some(stage.summary_binding(frame_slot)?),
            _ => None,
        };
        let tail_passes = match (&summary_frame, self.tail_summary.as_mut()) {
            (TailSummaryFrame::Twin { .. }, Some(stage)) => stage.passes_mut(),
            _ => &mut self.tail_pass,
        };
        let push = tail_passes.prepare_and_check(
            frame_slot,
            params,
            cleaned_cell,
            output_binding,
            frame_binding,
            style,
            lens_shading_binding,
            self.lut_cache.as_ref(),
            effective_lut_params,
            self.config.target_extent,
            window.cell_crop_offset,
            warp_binding,
            tail_output,
            TailExtraBindings {
                encoder: encoder_write.map(|write| write.storage_bindings()),
                summary: summary_binding,
            },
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

        // Картинка «для показа», которую пишет этот кадр: половинное превью прямого шага или собственная картинка.
        let shown_image = match (&mut self.half_preview, writes_half_preview) {
            (Some(preview), true) => preview,
            _ => &mut self.output_image,
        };
        shown_image
            .storage_image()
            .record_prepare_for_compute_write(command_buffer, shown_image.current_use());
        for image in encoder_write.iter().flat_map(|write| write.images()) {
            image.record_prepare_for_compute_write(&self.context, command_buffer);
        }
        match (&summary_frame, self.tail_summary.as_mut()) {
            (TailSummaryFrame::Twin { activation, variant }, Some(stage)) => stage.record_tail(
                command_buffer,
                frame_slot,
                (
                    *activation,
                    *variant,
                    WarpSummaryInputs::of_frame(
                        warp,
                        cleaned_cell.plane_mapping(),
                        window.valid_area_size,
                        cleaned_cell.origin_in_valid_area(),
                    ),
                ),
                params,
                &push,
                warp_mode,
                tail_output,
            )?,
            _ => self
                .tail_pass
                .record(command_buffer, frame_slot, params, &push, warp_mode, tail_output)?,
        }
        shown_image
            .storage_image()
            .record_compute_write_to_sampled_read(command_buffer, ConsumerStage::Fragment);
        for image in encoder_write.iter().flat_map(|write| write.images()) {
            image.record_finish_compute_write(&self.context, command_buffer);
        }
        self.timestamps.record_point(
            command_buffer,
            frame_slot,
            POINT_AFTER_TAIL,
            TimestampStage::ComputeShaderDone,
        )?;

        let frame_number = BackdropFrameNumber(self.next_frame_number);
        self.next_frame_number = self.next_frame_number.saturating_add(1);
        let shown_image = match (&mut self.half_preview, writes_half_preview) {
            (Some(preview), true) => preview,
            _ => &mut self.output_image,
        };
        shown_image.mark_written(
            frame_number,
            display_color_space,
            StorageImagePreviousUse::SampledRead(ConsumerStage::Fragment),
        );
        self.recorded_slots[frame_slot] = true;
        self.lut_baked_slots[frame_slot] = baked_lut;
        if let Some(wrote) = self.slot_wrote_half_preview.get_mut(frame_slot) {
            *wrote = writes_half_preview;
        }
        let written = if writes_half_preview {
            VideoPictureWritten::HalfPreviewOnly
        } else {
            VideoPictureWritten::FullOutput
        };
        Ok(VideoRecordReport { baked_lut, written })
    }
}
