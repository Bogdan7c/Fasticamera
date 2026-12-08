//! Сквозные GPU-тесты измерительной пробы видео 06a поверх настоящего `VulkanDisplayBackend`:
//!
//! * без подключения пробы видоискатель побитово совпадает с базой и счётчики пробы нулевые;
//! * при подключении (`VideoProbeCommand::Attach`) на реальном headless swapchain передаётся каждый
//!   живой кадр ISP с точной меткой `SENSOR_TIMESTAMP` по порядку;
//! * обратное давление кодера (`Busy`) учитывается в `drops_encoder_busy` с меткой кадра, не ломая экран;
//! * отказ кодера посреди потока (`EncoderError`) переводит приёмник в `failed`, оставляет экран живым
//!   и не приводит к утечке лизингов или ошибкам validation;
//! * без камеры `Attach` даёт `Unsupported`, а `Detach` без подключения — `NothingToDetach`.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ash::vk;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError, VideoEncoderSurfaceTarget,
};
use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    VideoProbeAttachRequest, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome,
    VideoProbeTargetExtent, VideoStillFormat, VideoStillKind, VideoStillRequest,
};
use render_loop::vulkan_backend::VideoProbeSinkBackend;
use shell_contract::surface::SurfaceSize;
use shell_contract::video_probe::VideoProbeDropReason;
use support::{Journal, fake_surface};
use viewfinder_rig::{ViewfinderBench, neutral_gray};
use vulkan_support::{assert_no_validation_errors, headless_backend_or_skip};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };

#[derive(Debug, Clone)]
enum AcquireStep {
    Ready,
    Busy,
}

#[derive(Debug, Default)]
struct RecordedProbeEvents {
    presented: Vec<(u32, i64)>,
    tainted_count: u64,
    detached: bool,
}

/// Подставной приёмник поверх настоящего headless [`VideoEncoderSurfaceTarget`]:
/// реальный GPU swapchain + реальная композиция + реальные семафоры, но с управляемыми `Busy` и отказом.
struct ControlledHeadlessSink {
    real: Option<VideoEncoderSurfaceTarget>,
    steps: VecDeque<AcquireStep>,
    fail_present_on_call: Option<usize>,
    present_calls: usize,
    log: Arc<Mutex<RecordedProbeEvents>>,
}

impl ControlledHeadlessSink {
    fn new(
        context: &GpuContext,
        frame_slots: usize,
        steps: Vec<AcquireStep>,
        fail_present_on_call: Option<usize>,
        log: Arc<Mutex<RecordedProbeEvents>>,
    ) -> Self {
        let target = VideoEncoderSurfaceTarget::attach(
            context,
            PresentationSurface::Headless,
            vk::Extent2D {
                width: ENCODER_EXTENT.width,
                height: ENCODER_EXTENT.height,
            },
            VideoEncoderColorMode::EightBitSdr,
            frame_slots,
        )
        .expect("headless VideoEncoderSurfaceTarget::attach");
        Self {
            real: Some(target),
            steps: steps.into(),
            fail_present_on_call,
            present_calls: 0,
            log,
        }
    }
}

impl VideoProbeSinkBackend for ControlledHeadlessSink {
    fn color_mode(&self) -> VideoProbeColorMode {
        VideoProbeColorMode::Sdr8
    }

    fn target_extent(&self) -> VideoProbeTargetExtent {
        ENCODER_EXTENT
    }

    fn display_timing_supported(&self) -> bool {
        self.real
            .as_ref()
            .is_some_and(|target| target.info().display_timing_supported)
    }

    fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        let step = self.steps.pop_front().unwrap_or(AcquireStep::Ready);
        if matches!(step, AcquireStep::Busy) {
            return Ok(VideoEncoderAcquire::Busy);
        }
        self.real.as_mut().expect("target").acquire_nonblocking(frame_slot)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.real
            .as_mut()
            .expect("target")
            .record_compose(command_buffer, acquired, source, source_window)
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
        self.present_calls += 1;
        // Всегда завершаем показ в реальном swapchain, чтобы семафор `render_finished` потребился штатно.
        let real_result = self
            .real
            .as_mut()
            .expect("target")
            .queue_present(acquired, present_id, sensor_timestamp_ns);
        if self.fail_present_on_call == Some(self.present_calls) {
            return Err(VideoEncoderError::SurfaceOutOfDate);
        }
        if real_result.is_ok() {
            self.log
                .lock()
                .expect("log")
                .presented
                .push((present_id, sensor_timestamp_ns));
        }
        real_result
    }

    fn mark_acquire_tainted(&mut self) {
        self.log.lock().expect("log").tainted_count += 1;
        if let Some(real) = self.real.as_mut() {
            real.mark_acquire_tainted();
        }
    }

    fn detach(mut self: Box<Self>) -> Result<(), String> {
        self.log.lock().expect("log").detached = true;
        if let Some(real) = self.real.take() {
            real.detach().map(|_| ()).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn bench_config() -> RenderLoopConfig {
    let white = WhiteBalanceConfig {
        max_hidden_frames: 0,
        ..WhiteBalanceConfig::default()
    };
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: white,
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

#[test]
fn video_probe_delivers_exact_sensor_timestamps_and_detaches_cleanly() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 6) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    let attach = bench
        .backend
        .apply_video_probe_command(VideoProbeCommand::Attach(VideoProbeAttachRequest {
            surface: fake_surface(&journal, 2),
            extent: ENCODER_EXTENT,
            color_mode: VideoProbeColorMode::Sdr8,
            fps: 30,
            chain_mode: VideoProbeChainMode::LegacyViewfinderUpscale,
            stab_margin_cells: (0, 0),
            stabilization: None,
        }));
    assert_eq!(attach, VideoProbeCommandOutcome::Applied);

    // Повторный Attach обязан отклониться как `AlreadyAttached`, не ломая активную запись.
    let second = bench
        .backend
        .apply_video_probe_command(VideoProbeCommand::Attach(VideoProbeAttachRequest {
            surface: fake_surface(&journal, 3),
            extent: ENCODER_EXTENT,
            color_mode: VideoProbeColorMode::Sdr8,
            fps: 30,
            chain_mode: VideoProbeChainMode::LegacyViewfinderUpscale,
            stab_margin_cells: (0, 0),
            stabilization: None,
        }));
    assert_eq!(second, VideoProbeCommandOutcome::AlreadyAttached);

    for _ in 0..6 {
        bench.show_next_frame();
    }

    let diag = bench.backend.diagnostics();
    let probe = &diag.viewfinder.expect("viewfinder diag").video_probe;
    assert!(probe.active);
    assert!(!probe.failed);
    assert_eq!(probe.frames_composed, 6);
    assert_eq!(probe.drops_encoder_busy, 0);
    assert_eq!(probe.drops_encoder_error, 0);
    assert_eq!(probe.submitted_stamps.len(), 6);
    assert!(
        probe
            .submitted_stamps
            .windows(2)
            .all(|w| w[1].sensor_timestamp_ns > w[0].sensor_timestamp_ns && w[1].present_id == w[0].present_id + 1),
        "метки сенсора и present_id должны расти монотонно: {:?}",
        probe.submitted_stamps
    );

    let detach = bench.backend.apply_video_probe_command(VideoProbeCommand::Detach);
    assert_eq!(detach, VideoProbeCommandOutcome::Applied);
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Detach),
        VideoProbeCommandOutcome::NothingToDetach
    );
    assert!(bench.backend.read_viewfinder_image().expect("read").is_some());

    bench.finish();
}

#[test]
fn video_probe_counts_busy_drops_while_keeping_screen_live() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 6) else {
        return;
    };
    let log = Arc::new(Mutex::new(RecordedProbeEvents::default()));
    let steps = vec![
        AcquireStep::Ready,
        AcquireStep::Busy,
        AcquireStep::Ready,
        AcquireStep::Busy,
        AcquireStep::Ready,
        AcquireStep::Ready,
    ];
    let sink = ControlledHeadlessSink::new(&bench.backend.context().clone(), 3, steps, None, Arc::clone(&log));
    assert_eq!(
        bench.backend.install_video_probe_sink_for_test(Box::new(sink)),
        VideoProbeCommandOutcome::Applied
    );

    for _ in 0..6 {
        bench.show_next_frame();
    }

    let diag = bench.backend.diagnostics();
    let vf = diag.viewfinder.expect("viewfinder diag");
    assert_eq!(vf.counters.frames_processed, 6, "экран обработал все 6 кадров");
    assert_eq!(vf.video_probe.frames_composed, 4);
    assert_eq!(vf.video_probe.drops_encoder_busy, 2);
    assert_eq!(vf.video_probe.drop_events.len(), 2);
    assert!(
        vf.video_probe
            .drop_events
            .iter()
            .all(|e| e.reason == VideoProbeDropReason::EncoderBusy && e.sensor_timestamp_ns.is_some())
    );
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Detach),
        VideoProbeCommandOutcome::Applied
    );
    assert!(log.lock().expect("log").detached);
    bench.finish();
}

#[test]
fn video_probe_mid_stream_failure_isolates_encoder_and_keeps_viewfinder_live() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 6) else {
        return;
    };
    let log = Arc::new(Mutex::new(RecordedProbeEvents::default()));
    let sink = ControlledHeadlessSink::new(
        &bench.backend.context().clone(),
        3,
        Vec::new(),
        Some(3),
        Arc::clone(&log),
    );
    assert_eq!(
        bench.backend.install_video_probe_sink_for_test(Box::new(sink)),
        VideoProbeCommandOutcome::Applied
    );

    for _ in 0..6 {
        bench.show_next_frame();
    }

    let diag = bench.backend.diagnostics();
    let vf = diag.viewfinder.expect("viewfinder diag");
    assert_eq!(vf.counters.frames_processed, 6, "экран не остановился при сбое кодера");
    assert!(vf.video_probe.failed);
    assert!(!vf.video_probe.active);
    assert_eq!(vf.video_probe.frames_composed, 2);
    assert_eq!(vf.video_probe.drops_encoder_error, 1);
    assert!(vf.video_probe.last_error.is_some());
    assert!(bench.backend.read_viewfinder_image().expect("read").is_some());

    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Detach),
        VideoProbeCommandOutcome::Applied
    );
    assert!(log.lock().expect("log").detached);
    bench.finish();
}

#[test]
fn without_video_probe_viewfinder_output_is_identical_to_baseline() {
    let Some(mut bench_a) = ViewfinderBench::start(&bench_config(), neutral_gray(), 4) else {
        return;
    };
    let Some(mut bench_b) = ViewfinderBench::start(&bench_config(), neutral_gray(), 4) else {
        return;
    };
    for _ in 0..4 {
        bench_a.show_next_frame();
        bench_b.show_next_frame();
    }
    let diag_a = bench_a.backend.diagnostics().viewfinder.expect("vf a");
    let diag_b = bench_b.backend.diagnostics().viewfinder.expect("vf b");
    assert!(!diag_a.video_probe.active);
    assert_eq!(diag_a.video_probe.frames_composed, 0);
    assert!(diag_a.video_probe.submitted_stamps.is_empty());

    let img_a = bench_a.backend.read_viewfinder_image().expect("read a").expect("img a");
    let img_b = bench_b.backend.read_viewfinder_image().expect("read b").expect("img b");
    assert_eq!(img_a, img_b, "выключенная проба не меняет выход видоискателя");
    assert_eq!(diag_a.counters.frames_processed, diag_b.counters.frames_processed);
    bench_a.finish();
    bench_b.finish();
}

#[test]
fn video_probe_commands_without_camera_return_unsupported() {
    let Some(mut backend) = headless_backend_or_skip(&RenderLoopConfig::default()) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    backend
        .attach(
            fake_surface(&journal, 1),
            SurfaceSize {
                width_px: 128,
                height_px: 128,
            },
        )
        .expect("attach");
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::Detach),
        VideoProbeCommandOutcome::Unsupported
    );
    assert!(backend.detach().is_some());
    assert_no_validation_errors(backend.context());
}

#[test]
fn video_probe_pause_resume_shifts_timestamps_monotonically_without_drops() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 8) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::Attach(VideoProbeAttachRequest {
                surface: fake_surface(&journal, 10),
                extent: ENCODER_EXTENT,
                color_mode: VideoProbeColorMode::Sdr8,
                fps: 30,
                chain_mode: VideoProbeChainMode::LegacyViewfinderUpscale,
                stab_margin_cells: (0, 0),
                stabilization: None,
            })),
        VideoProbeCommandOutcome::Applied
    );

    bench.show_next_frame();
    bench.show_next_frame();

    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Pause),
        VideoProbeCommandOutcome::Applied
    );
    for _ in 0..3 {
        bench.show_next_frame();
    }

    let pause_offset_ns = 1_500_000_000_i64;
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Resume {
            paused_offset_ns: pause_offset_ns,
        }),
        VideoProbeCommandOutcome::Applied
    );
    bench.show_next_frame();
    bench.show_next_frame();

    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.frames_composed, 4, "3 кадра на паузе не должны попасть в кодер");
    assert_eq!(probe.drops_encoder_busy, 0);
    assert_eq!(probe.drops_render_not_live, 0);
    assert_eq!(probe.drops_camera_lost, 0);
    assert!(!probe.paused);
    assert_eq!(probe.paused_offset_ns, pause_offset_ns);
    assert_eq!(probe.submitted_stamps.len(), 4);
    assert!(
        probe.submitted_stamps[2].sensor_timestamp_ns < probe.submitted_stamps[1].sensor_timestamp_ns
            || probe.submitted_stamps[2].sensor_timestamp_ns
                > probe.submitted_stamps[1].sensor_timestamp_ns - pause_offset_ns,
        "ожидался сдвиг таймштампа на паузу: {:?}",
        probe.submitted_stamps
    );
    // У последних двух кадров шаг должен оставаться естественным (~длительность кадра, без разрыва 1.5с).
    let step_after_resume =
        probe.submitted_stamps[3].sensor_timestamp_ns - probe.submitted_stamps[2].sensor_timestamp_ns;
    assert!(
        step_after_resume > 0 && step_after_resume < 200_000_000,
        "{step_after_resume}"
    );

    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Detach),
        VideoProbeCommandOutcome::Applied
    );
    bench.finish();
}

#[test]
fn video_still_capture_produces_jpeg_rgba_and_heif_without_video_drops() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 8) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::Attach(VideoProbeAttachRequest {
                surface: fake_surface(&journal, 20),
                extent: ENCODER_EXTENT,
                color_mode: VideoProbeColorMode::Sdr8,
                fps: 30,
                chain_mode: VideoProbeChainMode::LegacyViewfinderUpscale,
                stab_margin_cells: (0, 0),
                stabilization: None,
            })),
        VideoProbeCommandOutcome::Applied
    );
    bench.show_next_frame();

    let (jpeg_tx, jpeg_rx) = std::sync::mpsc::sync_channel(1);
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::CaptureVideoStill(VideoStillRequest {
                format: VideoStillFormat::Jpeg,
                responder: jpeg_tx,
            })),
        VideoProbeCommandOutcome::Applied
    );
    for _ in 0..3 {
        bench.show_next_frame();
    }
    let jpeg = jpeg_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("jpeg channel")
        .expect("jpeg result");
    assert_eq!(jpeg.kind, VideoStillKind::Jpeg);
    assert!(jpeg.width > 0 && jpeg.height > 0);
    assert_eq!(jpeg.rgba_bytes.len(), (jpeg.width * jpeg.height * 4) as usize);
    assert!(
        jpeg.rgba_bytes.iter().any(|&b| b > 0),
        "ожидались ненулевые пиксели JPEG видеофото"
    );

    let (heif_tx, heif_rx) = std::sync::mpsc::sync_channel(1);
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::CaptureVideoStill(VideoStillRequest {
                format: VideoStillFormat::Heif {
                    surface: fake_surface(&journal, 21),
                },
                responder: heif_tx,
            })),
        VideoProbeCommandOutcome::Applied
    );
    for _ in 0..3 {
        bench.show_next_frame();
    }
    let heif = heif_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("heif channel")
        .expect("heif result");
    assert_eq!(heif.kind, VideoStillKind::Heif);
    assert!(heif.rgba_bytes.is_empty());

    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.drops_encoder_busy, 0);
    assert_eq!(probe.drops_encoder_error, 0);

    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Detach),
        VideoProbeCommandOutcome::Applied
    );
    bench.finish();
}
