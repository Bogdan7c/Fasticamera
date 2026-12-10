//! Сквозные RADV-тесты `HLG10`, `PQ10`, `ACEScct10` и экранного `View Assist` в `VulkanDisplayBackend`:
//! 1. `HLG10`, `PQ10 (1000 нит)` и `ACEScct10` успешно работают через единую цепочку `16b` без ошибок VVL и утечек.
//! 2. Живое переключение `VideoProbeCommand::SetViewAssist` (`FlatLog ↔ Rec709Preview`) при неизменном кадре
//!    не меняет `VideoOutputImage` (разница `0/0/0`, второго прогона ISP нет) и обновляет диагностику.
//! 3. `acescct_to_sdr_preview` корректно преобразует реальные пиксели `VideoOutputImage`.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::HashMap;
use std::sync::Arc;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError, VideoEncoderSurfaceTarget,
};
use isp_model::image::DisplayGamut;
use isp_model::view_assist::acescct_to_sdr_preview;
use raw_frame_stream::{RawFrameLease, RawFrameStream, RawFrameStreamConfig, StreamEpoch};
use render_loop::backend::DisplayBackend;
use render_loop::config::{
    AutoPolicyPreset, DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, ViewfinderDenoiseAlignment,
    ViewfinderDenoiseConfig, ViewfinderDenoiseMode, ViewfinderDenoisePolicy, ViewfinderToneConfig, WhiteBalanceConfig,
};
use render_loop::viewfinder::{
    VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeTargetExtent,
    VideoViewAssistMode, ViewfinderMosaicPath, ViewfinderPreviewScale,
};
use render_loop::vulkan_backend::{
    CameraFrameImporter, CameraImportError, SubmissionSerial, VIDEO_ENCODER_LANES, VideoProbeSinkBackend,
    VulkanDisplayBackend,
};
use shell_contract::surface::SurfaceSize;
use support::{Journal, fake_surface};
use video_path_rig::{START_AT_ANY_FRAME, arm, arm_and_attach_sink, arm_spec, stop_and_disarm};
use viewfinder_rig::{
    BLACK_LEVEL, CellValues, GRAY_TS, MANUAL_KELVIN, Returned, bggr_sample, offer, stream_passport, timing,
};
use vulkan_support::{
    assert_no_validation_errors, assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white,
};

const SENSOR_SIZE: PixelSize = PixelSize::new(160, 120);
const VIDEO_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
const DISPLAY_SIZE: SurfaceSize = SurfaceSize {
    width_px: 96,
    height_px: 160,
};

/// Подставной приёмник поверх реального headless swapchain: headless WSI на ПК отдаёт только 8-bit,
/// поэтому для проверки `HLG10` / `PQ10` / `ACEScct10` в `VideoFastIsp` и `ImageCompositor` цветовой режим берётся
/// из спецификации взвода (`VideoArmSpec::color_mode`), а сам приёмник остаётся 8-битным.
struct TestColorModeSink {
    target: VideoEncoderSurfaceTarget,
}

impl TestColorModeSink {
    fn new(context: &GpuContext, frame_slots: usize) -> Self {
        let target = VideoEncoderSurfaceTarget::attach(
            context,
            PresentationSurface::Headless,
            vk::Extent2D {
                width: VIDEO_EXTENT.width,
                height: VIDEO_EXTENT.height,
            },
            VideoEncoderColorMode::EightBitSdr,
            frame_slots,
        )
        .expect("headless VideoEncoderSurfaceTarget::attach");
        Self { target }
    }
}

impl VideoProbeSinkBackend for TestColorModeSink {
    fn target_extent(&self) -> VideoProbeTargetExtent {
        VIDEO_EXTENT
    }

    fn display_timing_supported(&self) -> bool {
        self.target.info().display_timing_supported
    }

    fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        self.target.acquire_nonblocking(frame_slot)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.target
            .record_compose(command_buffer, acquired, source, source_window)
    }

    fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError> {
        self.target.collect_slot(frame_slot)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        self.target.queue_present(acquired, present_id, sensor_timestamp_ns)
    }

    fn mark_acquire_tainted(&mut self) {
        self.target.mark_acquire_tainted();
    }

    fn detach(self: Box<Self>) -> Result<(), String> {
        self.target.detach().map(|_| ()).map_err(|e| e.error.to_string())
    }
}

struct FixedQuadrantImporter {
    context: GpuContext,
    entries: HashMap<i64, (SyntheticRaw16, u64)>,
    counters: ImportCacheCounters,
}

impl FixedQuadrantImporter {
    fn new(context: GpuContext) -> Self {
        Self {
            context,
            entries: HashMap::new(),
            counters: ImportCacheCounters::default(),
        }
    }
}

fn quadrant_cell(x: u32, y: u32) -> CellValues {
    let right = x >= SENSOR_SIZE.width / 2;
    let bottom = y >= SENSOR_SIZE.height / 2;
    match (right, bottom) {
        (false, false) => CellValues {
            red: 720,
            green: 180,
            blue: 140,
        },
        (true, false) => CellValues {
            red: 160,
            green: 720,
            blue: 150,
        },
        (false, true) => CellValues {
            red: 140,
            green: 170,
            blue: 720,
        },
        (true, true) => CellValues {
            red: 520,
            green: 520,
            blue: 520,
        },
    }
}

impl CameraFrameImporter for FixedQuadrantImporter {
    fn import_frame(
        &mut self,
        lease: &RawFrameLease,
        submission: SubmissionSerial,
    ) -> Result<MosaicSource, CameraImportError> {
        let sensor_ts = lease.passport().sensor_timestamp.as_nanos();
        if let Some((source, last_use)) = self.entries.get_mut(&sensor_ts) {
            *last_use = submission.0;
            self.counters.hits += 1;
            return Ok(source.source());
        }
        self.counters.misses += 1;
        let texels: Vec<u16> = (0..SENSOR_SIZE.height)
            .flat_map(|y| {
                (0..SENSOR_SIZE.width).map(move |x| {
                    let cell = quadrant_cell(x, y);
                    bggr_sample(cell, x, y).max(BLACK_LEVEL)
                })
            })
            .collect();
        let source = SyntheticRaw16::new(&self.context, SENSOR_SIZE.width, SENSOR_SIZE.height, &texels)?;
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

fn config_off_denoise() -> RenderLoopConfig {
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
                mode: ViewfinderDenoiseMode::Off,
                alignment: ViewfinderDenoiseAlignment::GyroAndImage,
                policy: ViewfinderDenoisePolicy::Auto {
                    preset: AutoPolicyPreset::Balanced,
                },
                ..ViewfinderDenoiseConfig::default()
            },
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

type BackendRig = (
    VulkanDisplayBackend,
    RawFrameStream,
    StreamEpoch,
    Arc<Returned>,
    Arc<Journal>,
);

fn start_backend(config: &RenderLoopConfig) -> Option<BackendRig> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let white = held_white(MANUAL_KELVIN);
    let mut backend = headless_camera_backend_with_white_or_skip(
        config,
        stream.viewfinder(),
        Box::new(|context| Ok(Box::new(FixedQuadrantImporter::new(context.clone())))),
        white,
    )?;
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 1), DISPLAY_SIZE)
        .expect("surface");
    let mut passport = stream_passport();
    passport.buffer_size = SENSOR_SIZE;
    passport.valid_area = PixelRect {
        left: 0,
        top: 0,
        size: SENSOR_SIZE,
    };
    passport.sensor_area = camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(SENSOR_SIZE);
    passport.sensor_orientation = SensorOrientation::Degrees0;
    let epoch = stream.producer().begin_stream(Arc::new(passport)).epoch;
    Some((backend, stream, epoch, Arc::new(Returned::default()), journal))
}

fn drive_frames(
    backend: &mut VulkanDisplayBackend,
    stream: &RawFrameStream,
    epoch: StreamEpoch,
    returned: &Arc<Returned>,
    frame_idx: &mut u64,
    seq: &mut i64,
    count: usize,
) {
    for _ in 0..count {
        let ts = GRAY_TS + 16_666_667 * *seq;
        offer(stream, epoch, ts, *seq, returned);
        *seq += 1;
        let before = backend
            .diagnostics()
            .viewfinder
            .map_or(0, |v| v.counters.frames_processed);
        let mut reached = false;
        for _ in 0..16 {
            assert_presented_or_skipped(backend.render_with_video_steps(timing(*frame_idx)));
            *frame_idx += 1;
            let now = backend
                .diagnostics()
                .viewfinder
                .map_or(0, |v| v.counters.frames_processed);
            if now > before {
                reached = true;
                break;
            }
        }
        assert!(reached, "кадр не прошёл конвейер");
    }
    for _ in 0..3 {
        assert_presented_or_skipped(backend.render_with_video_steps(timing(*frame_idx)));
        *frame_idx += 1;
    }
}

#[test]
fn video_color_profiles_run_on_unified_chain_and_view_assist_keeps_output_image_identical() {
    let cfg = config_off_denoise();
    let Some((mut backend, stream, epoch, returned, _journal)) = start_backend(&cfg) else {
        return;
    };
    let mut fi = 0_u64;
    let mut seq = 1_i64;
    let ctx = backend.context().clone();

    // 1. HLG10 и PQ10 проходят без ошибок VVL и без пропусков кодера.
    for color_mode in [
        VideoProbeColorMode::Hlg10,
        VideoProbeColorMode::Pq10 {
            nominal_peak_nits: 1000,
        },
    ] {
        let sink = Box::new(TestColorModeSink::new(&ctx, VIDEO_ENCODER_LANES));
        arm_and_attach_sink(&mut backend, unified_spec(color_mode), sink, START_AT_ANY_FRAME);
        drive_frames(&mut backend, &stream, epoch, &returned, &mut fi, &mut seq, 2);
        let diag = backend.diagnostics().viewfinder.expect("diag");
        assert!(diag.video_probe.active);
        assert_eq!(diag.video_probe.color_mode, Some(color_mode));
        assert_eq!(diag.video_probe.drops_encoder_error, 0);
        stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    }

    // 2. ACEScct10 + View Assist (FlatLog -> Rec709Preview): VideoOutputImage совпадает 0/0/0,
    //    и переключение на лету меняет только экранный композитор без второго прогона ISP.
    let log_sink = Box::new(TestColorModeSink::new(&ctx, VIDEO_ENCODER_LANES));
    arm_and_attach_sink(
        &mut backend,
        unified_spec(VideoProbeColorMode::LogAcescct10),
        log_sink,
        START_AT_ANY_FRAME,
    );
    drive_frames(&mut backend, &stream, epoch, &returned, &mut fi, &mut seq, 2);
    let diag_flat = backend.diagnostics().viewfinder.expect("diag");
    assert_eq!(diag_flat.video_probe.view_assist, VideoViewAssistMode::FlatLog);
    let flat_out = backend.read_video_output_image().expect("read").expect("video out");

    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::SetViewAssist(VideoViewAssistMode::Rec709Preview)),
        VideoProbeCommandOutcome::Applied
    );
    drive_frames(&mut backend, &stream, epoch, &returned, &mut fi, &mut seq, 2);
    let diag_assist = backend.diagnostics().viewfinder.expect("diag");
    assert_eq!(diag_assist.video_probe.view_assist, VideoViewAssistMode::Rec709Preview);
    let assist_out = backend.read_video_output_image().expect("read").expect("video out");

    assert_eq!(
        flat_out.pixels, assist_out.pixels,
        "View Assist не должен запускать второй прогон ISP или менять VideoOutputImage"
    );

    for (label, idx) in [
        (
            "quarter_tl",
            ((flat_out.height / 4) * flat_out.width + flat_out.width / 4) as usize,
        ),
        (
            "quarter_br",
            ((flat_out.height * 3 / 4) * flat_out.width + flat_out.width * 3 / 4) as usize,
        ),
    ] {
        let p = flat_out.pixels[idx];
        let sdr_expected = acescct_to_sdr_preview([p[0], p[1], p[2]], DisplayGamut::Srgb);
        assert!(
            sdr_expected.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)),
            "{label}: acescct_to_sdr_preview вышел за [0,1]: {sdr_expected:?}"
        );
    }

    stop_and_disarm(&mut backend, START_AT_ANY_FRAME);
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::SetViewAssist(VideoViewAssistMode::FlatLog)),
        VideoProbeCommandOutcome::Applied
    );
    let diag_reset = backend.diagnostics().viewfinder.expect("diag");
    assert_eq!(diag_reset.video_probe.view_assist, VideoViewAssistMode::FlatLog);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_no_validation_errors(&ctx);
}

/// Спецификация единой цепочки 60 к/с без стабилизации для цвета `color_mode`.
fn unified_spec(color_mode: VideoProbeColorMode) -> render_loop::viewfinder::VideoArmSpec {
    arm_spec(
        VideoProbeTargetExtent { width: 128, height: 72 },
        color_mode,
        video_contract::VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

/// `View Assist` — свойство экрана: переживает перевзвод с другой спецификацией и пересоздание рисовальщика
/// камеры (новая surface), а взвод восстанавливается на новой сессии без новой команды `Arm`.
#[test]
fn view_assist_and_arm_survive_re_arm_and_surface_recreation() {
    let cfg = config_off_denoise();
    let Some((mut backend, stream, epoch, returned, journal)) = start_backend(&cfg) else {
        return;
    };
    let mut fi = 0_u64;
    let mut seq = 1_i64;
    let ctx = backend.context().clone();

    arm(&mut backend, unified_spec(VideoProbeColorMode::LogAcescct10));
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::SetViewAssist(VideoViewAssistMode::Rec709Preview)),
        VideoProbeCommandOutcome::Applied
    );
    drive_frames(&mut backend, &stream, epoch, &returned, &mut fi, &mut seq, 2);

    // Перевзвод с другим цветом пересоздаёт цепочку, но экранный ассистент не сбрасывается.
    arm(&mut backend, unified_spec(VideoProbeColorMode::Hlg10));
    drive_frames(&mut backend, &stream, epoch, &returned, &mut fi, &mut seq, 2);
    assert_eq!(
        backend.screen_view_assist_for_test(),
        Some(VideoViewAssistMode::Rec709Preview)
    );
    let diag = backend.diagnostics().viewfinder.expect("diag");
    assert_eq!(diag.video_probe.view_assist, VideoViewAssistMode::Rec709Preview);
    assert_eq!(diag.video_probe.color_mode, Some(VideoProbeColorMode::Hlg10));

    // Пересоздание рисовальщика (surface ушла и пришла): сессия новая, взвод и ассистент восстановлены.
    assert!(backend.detach().is_some());
    backend
        .attach(fake_surface(&journal, 7), DISPLAY_SIZE)
        .expect("surface again");
    assert_eq!(
        backend.screen_view_assist_for_test(),
        Some(VideoViewAssistMode::Rec709Preview)
    );
    drive_frames(&mut backend, &stream, epoch, &returned, &mut fi, &mut seq, 2);
    let restored = backend.diagnostics().viewfinder.expect("diag").video_probe;
    assert_eq!(restored.phase, render_loop::viewfinder::VideoPathPhase::Armed);
    assert!(
        backend.read_video_output_image().expect("read").is_some(),
        "взведённая цепочка снова даёт выход без новой команды Arm"
    );

    video_path_rig::disarm_and_settle(&mut backend);
    stream.producer().end_stream(epoch);
    assert!(backend.detach().is_some());
    assert_no_validation_errors(&ctx);
}
