//! Сквозные GPU-тесты измерительной пробы видео 06a поверх настоящего `VulkanDisplayBackend`:
//!
//! * без подключения пробы видоискатель побитово совпадает с базой и счётчики пробы нулевые;
//! * при взводе (`Arm`) и подключении кодера (`AttachEncoder`) на реальном headless swapchain передаётся каждый
//!   живой кадр ISP с точной меткой `SENSOR_TIMESTAMP` по порядку (кадр — свой шаг видео);
//! * обратное давление кодера (`Busy`) учитывается в `drops_encoder_busy` с меткой кадра, не ломая экран;
//! * отказ кодера посреди потока (`EncoderError`) переводит приёмник в `failed`, оставляет экран живым
//!   и не приводит к утечке лизингов или ошибкам validation;
//! * без камеры команды дают `Unsupported`, а `DetachEncoder` без подключения — `NothingToDetach`;
//! * пауза — окно меток сенсора: кадры окна не пишутся, метки после возобновления идут без разрыва.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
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
    PausedOffset, RecordBoundary, StillResponder, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeTargetExtent, VideoStillFormat, VideoStillKind,
    VideoStillRequest,
};
use render_loop::vulkan_backend::{VIDEO_ENCODER_LANES, VideoProbeSinkBackend};
use shell_contract::surface::SurfaceSize;
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::{START_AT_ANY_FRAME, arm, arm_and_attach_sink, arm_spec, attach_encoder_command, stop_and_disarm};
use viewfinder_rig::{FRAME_STEP_NANOS, ViewfinderBench, frame_timestamp, neutral_gray};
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

/// Спецификация отладочного пути 06a (видоискатель + растяжение в кодер), 30 к/с.
fn legacy_spec() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps30,
        VideoProbeChainMode::LegacyViewfinderUpscale,
    )
}

/// Граница стопа: кадр `index` стенда уже записан — хвост в файле, кодер отключается сразу.
fn stop_after_frame(index: usize) -> RecordBoundary {
    RecordBoundary::from_nanos(frame_timestamp(index))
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
    let spec = legacy_spec();
    arm(&mut bench.backend, spec);
    let attach = attach_encoder_command(&mut bench.backend, &journal, 2, &spec, START_AT_ANY_FRAME);
    assert_eq!(attach, VideoProbeCommandOutcome::Applied);

    // Повторное подключение обязано отклониться как `AlreadyAttached`, не ломая активную запись.
    let second = attach_encoder_command(&mut bench.backend, &journal, 3, &spec, START_AT_ANY_FRAME);
    assert_eq!(second, VideoProbeCommandOutcome::AlreadyAttached);

    for _ in 0..6 {
        bench.show_next_frame();
    }
    bench.flush_encoder_presents();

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

    stop_and_disarm(&mut bench.backend, stop_after_frame(5));
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::DetachEncoder {
                ends_at: stop_after_frame(5)
            }),
        VideoProbeCommandOutcome::NothingToDetach
    );
    let closed = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert!(!closed.active);
    assert_eq!(closed.encoder_sessions_closed, 1);
    assert!(bench.backend.read_viewfinder_image().expect("read").is_some());

    bench.finish();
}

/// Короткая занятость кодера (картинка освобождается к следующему пробуждению) кадров не стоит: шаг ждёт в очереди,
/// ISP на кадр, который кодер не примет, не тратится, и кадр уходит в файл с опозданием на пробуждение.
#[test]
fn video_probe_short_encoder_busy_delays_frames_without_losing_any() {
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
    let sink = ControlledHeadlessSink::new(
        &bench.backend.context().clone(),
        VIDEO_ENCODER_LANES,
        steps,
        None,
        Arc::clone(&log),
    );
    arm_and_attach_sink(&mut bench.backend, legacy_spec(), Box::new(sink), START_AT_ANY_FRAME);

    for _ in 0..6 {
        bench.show_next_frame();
    }
    bench.flush_encoder_presents();

    let diag = bench.backend.diagnostics();
    let vf = diag.viewfinder.expect("viewfinder diag");
    assert_eq!(vf.counters.frames_processed, 6, "экран обработал все 6 кадров");
    assert_eq!(vf.video_probe.frames_composed, 6, "все кадры дошли до кодера");
    assert_eq!(
        vf.video_probe.drops_encoder_busy, 0,
        "краткая занятость кадров не стоит"
    );
    assert!(vf.video_probe.drop_events.is_empty());
    assert_eq!(
        vf.video_probe.steps_waited_for_encoder_image, 2,
        "два шага отложены на пробуждение: кадры ждали в очереди"
    );
    stop_and_disarm(&mut bench.backend, stop_after_frame(5));
    assert!(log.lock().expect("log").detached);
    bench.finish();
}

/// Занятость кодера на несколько пробуждений подряд (меньше глубины очереди) тоже кадров не стоит: «предела ожидания»
/// нет, кадр ждёт в очереди видоискателя, пока кодер не освободит картинку.
#[test]
fn video_probe_a_longer_busy_window_still_loses_no_frame_while_the_queue_holds() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 6) else {
        return;
    };
    let log = Arc::new(Mutex::new(RecordedProbeEvents::default()));
    // Три `Busy` подряд: второй кадр ждёт три пробуждения.
    let steps = vec![
        AcquireStep::Ready,
        AcquireStep::Busy,
        AcquireStep::Busy,
        AcquireStep::Busy,
        AcquireStep::Ready,
        AcquireStep::Ready,
    ];
    let sink = ControlledHeadlessSink::new(
        &bench.backend.context().clone(),
        VIDEO_ENCODER_LANES,
        steps,
        None,
        Arc::clone(&log),
    );
    arm_and_attach_sink(&mut bench.backend, legacy_spec(), Box::new(sink), START_AT_ANY_FRAME);

    for _ in 0..6 {
        bench.show_next_frame();
    }
    bench.flush_encoder_presents();

    let diag = bench.backend.diagnostics();
    let vf = diag.viewfinder.expect("viewfinder diag");
    assert_eq!(vf.counters.frames_processed, 6, "экран обработал все 6 кадров");
    assert_eq!(vf.video_probe.frames_composed, 6, "ни один кадр не потерян");
    assert_eq!(vf.video_probe.drops_encoder_busy, 0);
    assert_eq!(
        (vf.video_probe.drops_camera_lost, vf.video_probe.drops_queue_overflow),
        (0, 0),
        "очередь глубже ожидания: ничто не вытеснено"
    );
    assert!(
        vf.video_probe.steps_waited_for_encoder_image >= 1,
        "шаг ждал картинку кодера"
    );
    assert!(
        vf.video_probe.drop_events.is_empty(),
        "потерь нет: событий пропуска нет"
    );
    stop_and_disarm(&mut bench.backend, stop_after_frame(5));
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
        VIDEO_ENCODER_LANES,
        Vec::new(),
        Some(3),
        Arc::clone(&log),
    );
    arm_and_attach_sink(&mut bench.backend, legacy_spec(), Box::new(sink), START_AT_ANY_FRAME);

    for _ in 0..6 {
        bench.show_next_frame();
    }
    bench.flush_encoder_presents();

    let diag = bench.backend.diagnostics();
    let vf = diag.viewfinder.expect("viewfinder diag");
    assert_eq!(vf.counters.frames_processed, 6, "экран не остановился при сбое кодера");
    assert!(vf.video_probe.failed);
    assert!(!vf.video_probe.active);
    assert_eq!(vf.video_probe.frames_composed, 2);
    assert_eq!(vf.video_probe.drops_encoder_error, 1);
    assert!(vf.video_probe.last_error.is_some());
    assert!(bench.backend.read_viewfinder_image().expect("read").is_some());

    stop_and_disarm(&mut bench.backend, stop_after_frame(5));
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
        backend.apply_video_probe_command(VideoProbeCommand::DetachEncoder {
            ends_at: START_AT_ANY_FRAME
        }),
        VideoProbeCommandOutcome::Unsupported
    );
    assert_eq!(
        backend.apply_video_probe_command(VideoProbeCommand::Arm(legacy_spec())),
        VideoProbeCommandOutcome::Unsupported
    );
    assert!(backend.detach().is_some());
    assert_no_validation_errors(backend.context());
}

#[test]
fn video_probe_pause_window_is_excluded_and_resumed_timestamps_continue_without_gap() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 8) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    let spec = legacy_spec();
    arm(&mut bench.backend, spec);
    assert_eq!(
        attach_encoder_command(&mut bench.backend, &journal, 10, &spec, START_AT_ANY_FRAME),
        VideoProbeCommandOutcome::Applied
    );

    bench.show_next_frame();
    bench.show_next_frame();

    // Окно паузы — метки сенсора кадров 2..=4; возобновление с кадра 5 со сдвигом ровно на окно.
    let pause_at = RecordBoundary::from_nanos(frame_timestamp(2));
    let resume_at = RecordBoundary::from_nanos(frame_timestamp(5));
    let paused_offset = PausedOffset::from_nanos(frame_timestamp(5) - frame_timestamp(2));
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::Pause { at: pause_at }),
        VideoProbeCommandOutcome::Applied
    );
    for _ in 0..3 {
        bench.show_next_frame();
    }
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Resume {
            at: resume_at,
            paused_offset,
        }),
        VideoProbeCommandOutcome::Applied
    );
    bench.show_next_frame();
    bench.show_next_frame();
    bench.flush_encoder_presents();

    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.frames_composed, 4, "3 кадра окна паузы не должны попасть в кодер");
    assert_eq!(probe.paused_window_frames, 3);
    assert_eq!(probe.drops_encoder_busy, 0);
    assert_eq!(probe.drops_render_not_live, 0);
    assert_eq!(probe.drops_camera_lost, 0);
    assert!(!probe.paused);
    assert_eq!(probe.paused_offset_ns, paused_offset.as_nanos());
    let pts: Vec<i64> = probe
        .submitted_stamps
        .iter()
        .map(|stamp| stamp.sensor_timestamp_ns)
        .collect();
    // Файл без разрыва: метки 0,1 до паузы и 5,6 после неё со сдвигом — ровный шаг кадра.
    let expected: Vec<i64> = (0..4)
        .map(|index| frame_timestamp(0) + FRAME_STEP_NANOS * index)
        .collect();
    assert_eq!(pts, expected);
    // Входы частоты сенсора за запись (`video-budget`): метка сенсора первого кадра файла и метка ФАЙЛА последнего. Паузу
    // (3 кадра) метки уже вычли: окно записи равно трём периодам кадра, и вычитать `paused_offset_ns` ещё раз нельзя.
    let first_frame = probe
        .recording_start
        .expect("итог старта записи")
        .first_frame_sensor_ts_ns;
    assert_eq!(first_frame, Some(frame_timestamp(0)));
    let last_stamp = probe.submitted_stamps.last().expect("метки есть").sensor_timestamp_ns;
    assert_eq!(
        last_stamp - frame_timestamp(0),
        3 * FRAME_STEP_NANOS,
        "окно записи без паузы"
    );
    assert_eq!(
        probe.paused_offset_ns,
        3 * FRAME_STEP_NANOS,
        "пауза учтена сдвигом, а не окном"
    );

    stop_and_disarm(&mut bench.backend, stop_after_frame(6));
    bench.finish();
}

#[test]
fn video_still_capture_produces_jpeg_rgba_and_heif_without_video_drops() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 8) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    let spec = legacy_spec();
    arm(&mut bench.backend, spec);
    assert_eq!(
        attach_encoder_command(&mut bench.backend, &journal, 20, &spec, START_AT_ANY_FRAME),
        VideoProbeCommandOutcome::Applied
    );
    bench.show_next_frame();

    let (jpeg_tx, jpeg_rx) = std::sync::mpsc::sync_channel(1);
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::CaptureVideoStill(VideoStillRequest::new(
                VideoStillFormat::Jpeg,
                StillResponder::new(jpeg_tx),
                std::time::Instant::now(),
            ))),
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
    let jpeg_bytes = jpeg.rgba_bytes().expect("у JPEG есть пиксели на стороне хоста");
    assert_eq!(jpeg_bytes.len(), (jpeg.width * jpeg.height * 4) as usize);
    assert!(
        jpeg_bytes.iter().any(|&b| b > 0),
        "ожидались ненулевые пиксели JPEG видеофото"
    );

    let (heif_tx, heif_rx) = std::sync::mpsc::sync_channel(1);
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::CaptureVideoStill(VideoStillRequest::new(
                VideoStillFormat::Heif {
                    surface: fake_surface(&journal, 21),
                },
                StillResponder::new(heif_tx),
                std::time::Instant::now(),
            ))),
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
    assert!(
        heif.rgba_bytes().is_none(),
        "HEIF идёт GPU-в-GPU: пикселей на хосте нет"
    );

    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.drops_encoder_busy, 0);
    assert_eq!(probe.drops_encoder_error, 0);

    stop_and_disarm(&mut bench.backend, stop_after_frame(6));
    bench.finish();
}
