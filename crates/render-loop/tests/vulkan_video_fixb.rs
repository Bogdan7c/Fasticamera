//! Сквозные GPU-тесты исправлений видеопути (пакет FixB) на настоящем `VulkanDisplayBackend` (RADV, headless):
//! * шаги видео внутри тика идут по реальным монотонным часам, а не по будущему `expected_present` (срок хвоста
//!   стопа не срабатывает раньше времени);
//! * итог старта записи: выходы до подключения кодера учтены, звук выравнивается по первому записанному кадру;
//! * кадры look-ahead, сброшенные уходом потока, посчитаны.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
use shell_contract::time_source::{SystemTimeSource, TimeSource};
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::time::Duration;

use render_loop::backend::{DisplayBackend, FrameTiming, PresentTarget};
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoProbeCommandOutcome, VideoProbeTargetExtent,
};
use shell_contract::clock::MonotonicNanos;
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, arm_and_attach_sink, arm_spec};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Пауза между пробуждениями стенда: GPU успевает закончить шаги.
const WAKE_SPACING: Duration = Duration::from_millis(2);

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

fn spec_60() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::LegacyViewfinderUpscale,
    )
}

/// Реальное монотонное «сейчас» (те же часы, что у потока рендера).
fn real_now() -> MonotonicNanos {
    SystemTimeSource.monotonic().expect("монотонные часы читаются")
}

/// Тик показа с заданным `expected_present`.
fn timing_expecting(frame_index: u64, expected_present: MonotonicNanos) -> FrameTiming {
    FrameTiming {
        frame_index,
        vsync_sequence: frame_index + 1,
        skipped_vsyncs: 0,
        target: PresentTarget::latch_immediately(expected_present, expected_present),
    }
}

#[test]
fn stop_tail_deadline_uses_the_real_clock_and_not_the_future_expected_present_of_the_tick() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 4) else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    let mut frame_index = 0_u64;
    for index in 0..3 {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            index as i64 + 1,
            &bench.returned,
        );
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    // Стоп с границей, которой не будет (кадров больше нет): хвост ждёт до срока в 200 мс реального времени.
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::DetachEncoder {
                ends_at: RecordBoundary::from_nanos(frame_timestamp(1_000)),
            }),
        VideoProbeCommandOutcome::Applied
    );
    // Тик показа с `expected_present` через 10 с: это БУДУЩЕЕ время показа, а не «сейчас». Срок хвоста по такому
    // «сейчас» истёк бы мгновенно и кодер закрылся бы с таймаутом через миллисекунды после стопа.
    let far_future = MonotonicNanos::from_nanos(real_now().as_nanos() + 10_000_000_000);
    bench
        .backend
        .render_with_video_steps(timing_expecting(frame_index, far_future));
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(
        probe.stop_tail_timeouts, 0,
        "срок хвоста — по реальным часам: {probe:?}"
    );
    assert_eq!(probe.phase, VideoPathPhase::StoppingAtBoundary);
    assert!(!log.lock().expect("log").detached, "кодер ещё ждёт хвост");
    // Реальные 200 мс спустя срок честно истекает.
    std::thread::sleep(Duration::from_millis(260));
    bench
        .backend
        .render_with_video_steps(timing_expecting(frame_index + 1, far_future));
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.stop_tail_timeouts, 1, "{probe:?}");
    assert!(log.lock().expect("log").detached);
    video_path_rig::disarm_and_settle(&mut bench.backend);
    bench.finish();
}

#[test]
fn outputs_before_attach_are_counted_and_recording_start_reports_the_first_written_frame() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 6) else {
        return;
    };
    // Превью: взвод без кодера, кадры 0..=2 уходят только на экран.
    video_path_rig::arm(&mut bench.backend, spec_60());
    let mut frame_index = 0_u64;
    for index in 0..3 {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            index as i64 + 1,
            &bench.returned,
        );
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    // Приложение запросило старт на кадре 1, а кодер подключился только теперь: кадры 1 и 2 в файл попасть не могли.
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    assert_eq!(
        bench.backend.attach_video_encoder_sink_for_test(
            Box::new(sink),
            RecordBoundary::from_nanos(frame_timestamp(1)),
            video_stabilization::VideoOrientationHint::Landscape0
        ),
        VideoProbeCommandOutcome::Applied
    );
    let attached = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    let report = attached
        .recording_start
        .expect("итог старта известен сразу после подключения");
    assert_eq!(report.requested_ns, frame_timestamp(1));
    assert_eq!(
        report.gap_frames, 2,
        "кадры 1 и 2 ушли до подключения кодера: {report:?}"
    );
    assert_eq!(report.effective_ns, frame_timestamp(2) + 1, "{report:?}");
    assert_eq!(report.first_frame_sensor_ts_ns, None, "в файле ещё нет кадров");

    for index in 3..6 {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            index as i64 + 1,
            &bench.returned,
        );
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    for _ in 0..3 {
        bench.backend.render_with_video_steps(timing(frame_index));
        frame_index += 1;
        std::thread::sleep(WAKE_SPACING);
    }
    let presented: Vec<i64> = log.lock().expect("log").presented.iter().map(|&(_, pts)| pts).collect();
    assert_eq!(
        presented,
        (3..6).map(frame_timestamp).collect::<Vec<_>>(),
        "файл начинается с первого выхода после подключения"
    );
    let report = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("vf")
        .video_probe
        .recording_start
        .expect("итог старта");
    assert_eq!(
        report.first_frame_sensor_ts_ns,
        Some(frame_timestamp(3)),
        "начало звука — по метке первого записанного кадра: {report:?}"
    );
    video_path_rig::stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(5)));
    bench.finish();
}
