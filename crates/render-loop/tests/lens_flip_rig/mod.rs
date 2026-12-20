//! Общий стенд интеграционного теста `vulkan_video_lens_flip` (`InspectingHeadlessSink` + `BullseyeImporter`).

#![allow(
    dead_code,
    clippy::expect_used,
    clippy::panic,
    reason = "общий стенд сквозного теста RADV видеопереворота и зума"
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ash::vk;
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::control::ExposureBias;
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{FrameCaptureDetails, NoiseModelCoefficients, NoiseProfile, StreamPassport};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::{LensFacing, LensRole};
use camera_contract::lens_calibration::{OpticalAxis, UncalibratedReason};
use camera_contract::lens_shading::ValidAreaOnSensor;
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use camera_contract::viewfinder_crop::ZoomFactor;
use camera_contract::zoom::{LensGroup, LensZoomPoint, PreviewMirror, ZoomCatalog, ZoomRange, ZoomRatio};
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::source_window::{HorizontalMirror, SourceRotation, SourceWindow};
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::sync::GpuWaitFence;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError, VideoEncoderSurfaceTarget,
};
use raw_frame_stream::{OfferedFrame, RawFrameLease, RawFrameStream, StreamEpoch};
use render_loop::backend::{FrameTiming, PresentTarget};
use render_loop::config::{
    AutoPolicyPreset, DisplayColorConfig, PreviewScalePolicy, RenderLoopConfig, VideoPathAbConfig, ViewfinderConfig,
    ViewfinderDenoiseAlignment, ViewfinderDenoiseConfig, ViewfinderDenoiseMode, ViewfinderDenoisePolicy,
    ViewfinderToneConfig, WhiteBalanceConfig,
};
use render_loop::viewfinder::{VideoProbeTargetExtent, ViewfinderMosaicPath, ViewfinderPreviewScale};
use render_loop::vulkan_backend::{CameraFrameImporter, CameraImportError, SubmissionSerial, VideoProbeSinkBackend};
use shell_contract::clock::MonotonicNanos;
use shell_contract::surface::SurfaceSize;

use crate::viewfinder_rig::{
    BLACK_LEVEL, CellValues, FakeFrame, Returned, bggr_sample, capture_hints, stream_passport,
};

pub const BACK_SIZE: PixelSize = PixelSize::new(512, 384);
pub const FRONT_SIZE: PixelSize = PixelSize::new(288, 216);
pub const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent {
    width: 480,
    height: 270,
};
pub const DISPLAY_SIZE: SurfaceSize = SurfaceSize {
    width_px: 96,
    height_px: 160,
};

#[derive(Debug, Clone)]
pub struct RecordedComposeFrame {
    pub rotation: SourceRotation,
    pub mirror: HorizontalMirror,
    pub blur_radius_px: f32,
}

#[derive(Debug, Default)]
pub struct InspectLog {
    /// Компоновки, показанные кодеру (в порядке показа; при прямой записи соответствие с показами теряется).
    pub composed: Vec<RecordedComposeFrame>,
    /// Все компоновки в момент записи в командный буфер: сколько кадров прошло проходом переноса и какие.
    pub composes_recorded: Vec<RecordedComposeFrame>,
    pub presented: Vec<(u32, i64)>,
}

/// Отдаёт ли подставной кодер картинки под прямую запись ISP (по умолчанию нет: кадры идут проходом переноса, и
/// журнал `composed` видит каждый).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectWriteUse {
    /// Кадры в кодер идут проходом переноса.
    CopyOnly,
    /// Приёмник отдаёт картинки swapchain под прямую запись, если поверхность и формат это позволяют; в журнал
    /// `composed` тогда попадают только компоновки заполнителей.
    WhenSurfaceAllows,
}

pub struct InspectingHeadlessSink {
    direct: DirectWriteUse,
    real: Option<VideoEncoderSurfaceTarget>,
    extent: VideoProbeTargetExtent,
    /// Записанные, но ещё не показанные компоновки (у шага видео их может быть две: кадр и дубль фронта).
    pending_blur: std::collections::VecDeque<RecordedComposeFrame>,
    log: Arc<Mutex<InspectLog>>,
}

impl InspectingHeadlessSink {
    pub fn new(
        context: &GpuContext,
        frame_slots: usize,
        extent: VideoProbeTargetExtent,
        log: Arc<Mutex<InspectLog>>,
    ) -> Self {
        let target = VideoEncoderSurfaceTarget::attach(
            context,
            PresentationSurface::Headless,
            vk::Extent2D {
                width: extent.width,
                height: extent.height,
            },
            VideoEncoderColorMode::EightBitSdr,
            frame_slots,
        )
        .expect("headless VideoEncoderSurfaceTarget::attach");
        Self {
            direct: DirectWriteUse::CopyOnly,
            real: Some(target),
            extent,
            pending_blur: std::collections::VecDeque::new(),
            log,
        }
    }
}

impl InspectingHeadlessSink {
    /// Разрешает прямую запись ISP в картинки кодера.
    #[must_use]
    pub fn with_direct_write(mut self) -> Self {
        self.direct = DirectWriteUse::WhenSurfaceAllows;
        self
    }
}

impl VideoProbeSinkBackend for InspectingHeadlessSink {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        self.extent
    }

    fn display_timing_supported(&self) -> bool {
        self.real
            .as_ref()
            .is_some_and(|target| target.info().display_timing_supported)
    }

    fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        if self.direct == DirectWriteUse::WhenSurfaceAllows {
            // Headless WSI Mesa отвечает `NOT_READY` на каждый 32-й acquire без причины: повторяем.
            for _ in 0..20 {
                match self.real.as_mut().expect("target").acquire_nonblocking(frame_slot)? {
                    VideoEncoderAcquire::Busy => std::thread::sleep(std::time::Duration::from_millis(1)),
                    ready => return Ok(ready),
                }
            }
        }
        self.real.as_mut().expect("target").acquire_nonblocking(frame_slot)
    }

    fn supports_direct_write(&self) -> bool {
        self.direct == DirectWriteUse::WhenSurfaceAllows
            && self
                .real
                .as_ref()
                .is_some_and(|target| target.info().surface.direct_write.is_available())
    }

    fn direct_write_image(
        &mut self,
        acquired: AcquiredEncoderImage,
    ) -> Result<gpu_vulkan::video_encoder_target::EncoderDirectImage, GpuError> {
        self.real.as_ref().expect("target").direct_write_image(acquired)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.record_compose_with_view(
            command_buffer,
            acquired,
            source,
            source_window,
            &CompositeViewOptions::PASSTHROUGH,
        )
    }

    fn record_compose_with_view(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
        view: &CompositeViewOptions,
    ) -> Result<(), GpuError> {
        let recorded = RecordedComposeFrame {
            rotation: source_window.rotation(),
            mirror: source_window.mirror(),
            blur_radius_px: view.blur_radius_px,
        };
        self.log.lock().expect("log").composes_recorded.push(recorded.clone());
        self.pending_blur.push_back(recorded);
        self.real.as_mut().expect("target").record_compose_with_view(
            command_buffer,
            acquired,
            source,
            source_window,
            view,
        )
    }

    fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError> {
        self.real.as_mut().expect("target").collect_slot(frame_slot)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        let res = self
            .real
            .as_mut()
            .expect("target")
            .queue_present(acquired, present_id, sensor_timestamp_ns);
        if res.is_ok() {
            let mut log = self.log.lock().expect("log");
            if let Some(composed) = self.pending_blur.pop_front() {
                log.composed.push(composed);
            }
            log.presented.push((present_id, sensor_timestamp_ns));
        }
        res
    }

    fn mark_acquire_tainted(&mut self) {
        self.pending_blur.clear();
        if let Some(real) = self.real.as_mut() {
            real.mark_acquire_tainted();
        }
    }

    fn detach(mut self: Box<Self>) -> Result<(), String> {
        if let Some(real) = self.real.take() {
            real.detach().map(|_| ()).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

pub struct BullseyeImporter {
    context: GpuContext,
    entries: HashMap<i64, (SyntheticRaw16, u64)>,
    /// Готовые картинки по размеру кадра `(ширина, высота)`: их импорт не трогает GPU.
    prebuilt: HashMap<(u32, u32), SyntheticRaw16>,
    counters: ImportCacheCounters,
}

impl BullseyeImporter {
    pub fn new(context: GpuContext) -> Self {
        Self {
            context,
            entries: HashMap::new(),
            prebuilt: HashMap::new(),
            counters: ImportCacheCounters::default(),
        }
    }

    /// Картинки для размеров `sizes` собраны заранее: импорт кадра не отправляет работу на GPU (как импорт буфера камеры
    /// на телефоне). Нужно тестам, где GPU намеренно занят: загрузка кадра разовой командой ждала бы конца нагрузки.
    pub fn with_prebuilt_images(context: GpuContext, sizes: &[PixelSize]) -> Result<Self, CameraImportError> {
        let mut importer = Self::new(context);
        for size in sizes {
            let image = bullseye_image(&importer.context, *size)?;
            importer.prebuilt.insert((size.width, size.height), image);
        }
        Ok(importer)
    }
}

/// Сюжет «мишень» размером `size`, загруженный на GPU.
fn bullseye_image(context: &GpuContext, size: PixelSize) -> Result<SyntheticRaw16, CameraImportError> {
    let texels: Vec<u16> = (0..size.height)
        .flat_map(|y| {
            (0..size.width).map(move |x| {
                let cell = bullseye_cell(size.width, size.height, x, y);
                bggr_sample(cell, x, y).max(BLACK_LEVEL)
            })
        })
        .collect();
    Ok(SyntheticRaw16::new(context, size.width, size.height, &texels)?)
}

fn bullseye_cell(w: u32, h: u32, x: u32, y: u32) -> CellValues {
    let dx = (x as i32 - (w as i32) / 2).abs();
    let dy = (y as i32 - (h as i32) / 2).abs();
    // Решётка яркости по G нужна пирамидам совмещения `GyroAndImage`, чтобы кадры складывались в `FusedDenoiser`.
    let luma_grid = if (x / 4 + y / 4).is_multiple_of(2) { 140 } else { 260 };
    // Центр сенсора — яркий красный, края — тёмно-синий: при цифровом зуме `2×`/`4×`
    // красная центральная зона заполняет даже углы выходного кадра.
    if dx < (w as i32) / 8 && dy < (h as i32) / 8 {
        CellValues {
            red: 760,
            green: luma_grid,
            blue: 120,
        }
    } else {
        CellValues {
            red: 120,
            green: luma_grid,
            blue: 680,
        }
    }
}

impl CameraFrameImporter for BullseyeImporter {
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        let passport = lease.passport();
        let sensor_ts = passport.sensor_timestamp.as_nanos();
        if let Some((source, last_use)) = self.entries.get_mut(&sensor_ts) {
            *last_use = submission.0;
            self.counters.hits += 1;
            return Ok(source.source());
        }
        let size = passport.stream.valid_area.size;
        if let Some(image) = self.prebuilt.get(&(size.width, size.height)) {
            self.counters.hits += 1;
            return Ok(image.source());
        }
        self.counters.misses += 1;
        let source = bullseye_image(&self.context, size)?;
        let mosaic = source.source();
        self.entries.insert(sensor_ts, (source, submission.0));
        Ok(mosaic)
    }

    fn retire_completed(&mut self, completed: SubmissionSerial) {
        self.entries.retain(|_, (_, last_use)| *last_use > completed.0);
    }

    fn release_all_imports_gpu_idle(&mut self) {
        self.entries.clear();
    }

    fn imports_alive(&self) -> usize {
        self.entries.len()
    }

    fn cache_counters(&self) -> ImportCacheCounters {
        self.counters
    }
}

pub fn lens_catalog() -> Arc<ZoomCatalog> {
    let back_point = LensZoomPoint {
        camera: camera_id("2"),
        role: LensRole::Wide,
        native_ratio: ZoomRatio::ONE,
        equivalent_focal_mm: 24.0,
        optical_axis: OpticalAxis::Uncalibrated {
            reason: UncalibratedReason::NotReported,
        },
        active_array: BACK_SIZE,
        preview_mirror: PreviewMirror::None,
        max_digital_zoom: ZoomFactor::new(10.0).expect("max"),
    };
    let front_point = LensZoomPoint {
        camera: camera_id("1"),
        role: LensRole::Front,
        native_ratio: ZoomRatio::ONE,
        equivalent_focal_mm: 21.0,
        optical_axis: OpticalAxis::Uncalibrated {
            reason: UncalibratedReason::NotReported,
        },
        active_array: FRONT_SIZE,
        preview_mirror: PreviewMirror::Horizontal,
        max_digital_zoom: ZoomFactor::new(3.0).expect("max"),
    };
    Arc::new(ZoomCatalog {
        back: Some(LensGroup {
            facing: LensFacing::Back,
            range: ZoomRange {
                min: ZoomRatio::ONE,
                max: ZoomRatio::new(10.0).expect("10x"),
            },
            lenses: vec![back_point],
            stops: vec![],
        }),
        front: Some(LensGroup {
            facing: LensFacing::Front,
            range: ZoomRange {
                min: ZoomRatio::ONE,
                max: ZoomRatio::new(3.0).expect("3x"),
            },
            lenses: vec![front_point],
            stops: vec![],
        }),
    })
}

pub fn passport_for(id: &str, size: PixelSize, orientation: SensorOrientation) -> StreamPassport {
    let mut passport = stream_passport();
    passport.camera = camera_id(id);
    passport.buffer_size = size;
    passport.valid_area = PixelRect { left: 0, top: 0, size };
    passport.sensor_area = ValidAreaOnSensor::whole_active_array(size);
    passport.sensor_orientation = orientation;
    passport
}

pub fn render_config() -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
            mosaic_path: ViewfinderMosaicPath::CleanedMosaic,
            preview_scale: ViewfinderPreviewScale::ScreenSize,
            tone: ViewfinderToneConfig::default(),
            denoise: ViewfinderDenoiseConfig {
                mode: ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
                alignment: ViewfinderDenoiseAlignment::GyroAndImage,
                policy: ViewfinderDenoisePolicy::Auto {
                    preset: AutoPolicyPreset::Balanced,
                },
                ..ViewfinderDenoiseConfig::default()
            },
            ..ViewfinderConfig::default()
        },
        // Стенд читает картинку цепочки в размере файла (зум, цвет угла): превью прямого шага тут всегда полное, иначе
        // «картинка для показа» была бы вдвое меньше (экран стенда крошечный, и `fit_screen` выбрал бы половину).
        video_path_ab: VideoPathAbConfig {
            preview_scale: PreviewScalePolicy::AlwaysFull,
            ..VideoPathAbConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

pub fn timing_at(frame_index: u64, now_ns: i64) -> FrameTiming {
    let now = MonotonicNanos::from_nanos(now_ns);
    FrameTiming {
        frame_index,
        vsync_sequence: frame_index + 1,
        skipped_vsyncs: 0,
        target: PresentTarget::latch_immediately(now, now),
    }
}

pub fn corner_red_minus_blue(pixels: &[[f32; 4]], width: u32) -> f32 {
    // Берём левый верхний угол `8×8`: на 1× там тёмно-синее кольцо, на 4× туда попадает красный центр.
    let mut rb = 0.0_f32;
    let mut count = 0.0_f32;
    for y in 2..10 {
        for x in 2..10 {
            let px = pixels[(y * width + x) as usize];
            rb += px[0] - px[2];
            count += 1.0;
        }
    }
    rb / count
}

pub fn mean_luma(pixels: &[[f32; 4]]) -> f32 {
    let sum: f32 = pixels
        .iter()
        .map(|p| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2])
        .sum();
    sum / pixels.len().max(1) as f32
}

pub fn offer_with_noise(
    stream: &RawFrameStream,
    epoch: StreamEpoch,
    sensor_ts: i64,
    sequence: i64,
    returned: &Arc<Returned>,
) {
    let producer = stream.producer();
    let now = std::time::Instant::now();
    producer.offer_frame(
        epoch,
        OfferedFrame {
            sensor_timestamp: SensorTimestamp::from_nanos(sensor_ts),
            acquire_fence: GpuWaitFence::already_signaled(),
            frame: Box::new(FakeFrame::new(sensor_ts, Arc::clone(returned))),
        },
        now,
    );
    let mut color = capture_hints();
    color.noise_profile = Some(NoiseProfile(
        [NoiseModelCoefficients {
            scale: 2.0e-5,
            offset: 1.0e-7,
        }; 4],
    ));
    producer.offer_capture_result(
        epoch,
        FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(sequence),
                sensor_timestamp: Some(SensorTimestamp::from_nanos(sensor_ts)),
                exposure_time: Some(std::time::Duration::from_millis(10)),
                sensitivity_iso: Some(800),
                reported_frame_duration: None,
                rolling_shutter_skew: Some(std::time::Duration::from_millis(5)),
                three_a: ThreeAResultState::unreported(RequestOrigin::Repeating).with_exposure_stamp(
                    ExposureStamp::FromTarget {
                        compensation: ExposureBias::NONE,
                    },
                ),
            },
            color,
        },
        now,
    );
}
