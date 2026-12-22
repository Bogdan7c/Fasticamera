//! Снятие видеопути по частям (FixB2 #14) на настоящем `VulkanDisplayBackend` (RADV, headless): `Disarm` с ещё
//! дописываемым хвостом стопа принимается сразу, а разбор идёт на пробуждениях потока и ни на чём не блокируется.
//! Раньше хвост ждали сном по 2 мс до 200 мс (`drain_stop_tail`), а шаги — ожиданием до 2 с, пока поток рендера не
//! рисовал кадр и не двигал видео.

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

use std::sync::Arc;
use std::time::{Duration, Instant};

use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    RecordBoundary, VideoArmSpec, VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoProbeCommandOutcome, VideoProbeTargetExtent,
};
use support::Journal;
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, arm, arm_and_attach_sink, arm_spec, attach_encoder_command};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Бюджет одного пробуждения потока: заведомо меньше срока хвоста стопа (200 мс), заведомо больше обычного шага.
const WAKE_BUDGET: Duration = Duration::from_millis(60);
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

fn phase(bench: &mut ViewfinderBench) -> VideoPathPhase {
    bench.backend.diagnostics().viewfinder.expect("vf").video_probe.phase
}

/// Три кадра в кодер и стоп с границей, которой не будет: хвост ждёт срока (200 мс реального времени).
fn record_three_frames_and_stop_with_an_unreachable_boundary(
    bench: &mut ViewfinderBench,
) -> Arc<std::sync::Mutex<video_path_rig::EncoderLog>> {
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    for index in 0..3 {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            index as i64 + 1,
            &bench.returned,
        );
        bench.backend.render_with_video_steps(timing(index as u64));
        std::thread::sleep(WAKE_SPACING);
    }
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::DetachEncoder {
                ends_at: RecordBoundary::from_nanos(frame_timestamp(1_000)),
            }),
        VideoProbeCommandOutcome::Applied
    );
    log
}

fn wake(bench: &mut ViewfinderBench) -> Duration {
    let now = SystemTimeSource.monotonic().expect("монотонные часы читаются");
    let started = Instant::now();
    bench.backend.run_video_steps(now);
    started.elapsed()
}

#[test]
fn disarm_with_a_pending_stop_tail_returns_at_once_and_finishes_over_later_wakes_without_blocking() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 4) else {
        return;
    };
    let log = record_three_frames_and_stop_with_an_unreachable_boundary(&mut bench);

    // Команда принимается сразу: старый `drain_stop_tail` держал поток до срока хвоста (200 мс).
    let started = Instant::now();
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Disarm),
        VideoProbeCommandOutcome::Applied
    );
    let disarm_took = started.elapsed();
    assert!(
        disarm_took < WAKE_BUDGET,
        "Disarm не должен ждать хвост стопа: {disarm_took:?}"
    );
    assert_eq!(
        phase(&mut bench),
        VideoPathPhase::StoppingAtBoundary,
        "снятие только началось: хвост ещё не дописан"
    );
    // Повторный Disarm во время снятия ничего не меняет.
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Disarm),
        VideoProbeCommandOutcome::NothingToDetach
    );

    // Пробуждения потока доводят снятие; ни одно не блокирует поток дольше кадрового бюджета.
    let mut longest_wake = Duration::ZERO;
    let mut wakes = 0_u32;
    while phase(&mut bench) != VideoPathPhase::Disarmed {
        longest_wake = longest_wake.max(wake(&mut bench));
        wakes += 1;
        assert!(wakes < 2_000, "снятие не завершилось: {:?}", phase(&mut bench));
        std::thread::sleep(WAKE_SPACING);
    }
    assert!(
        longest_wake < WAKE_BUDGET,
        "самое долгое пробуждение {longest_wake:?} (бюджет {WAKE_BUDGET:?}): снятие блокирует поток"
    );
    assert!(
        wakes > 5,
        "хвост ждали пробуждениями, а не одним долгим вызовом: {wakes}"
    );

    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.stop_tail_timeouts, 1, "хвост закрыт по сроку: {probe:?}");
    assert_eq!(probe.teardown_blocking_fallbacks, 0, "{probe:?}");
    assert!(log.lock().expect("log").detached, "приёмник кодера отпущен");
    assert!(bench.backend.read_video_output_image().expect("read").is_none());
    bench.finish();
}

#[test]
fn a_new_arm_while_the_previous_teardown_is_still_running_finishes_it_first_and_is_counted() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 4) else {
        return;
    };
    let log = record_three_frames_and_stop_with_an_unreachable_boundary(&mut bench);
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Disarm),
        VideoProbeCommandOutcome::Applied
    );

    // Старый кодер ещё дописывает хвост, поэтому второй не подключается; ответ — прежний `AlreadyAttached`, а не
    // молчаливый успех на путь, который уходит.
    let journal = Arc::new(Journal::default());
    let during = attach_encoder_command(
        &mut bench.backend,
        &journal,
        5,
        &spec_60(),
        RecordBoundary::from_nanos(0),
    );
    assert_eq!(during, VideoProbeCommandOutcome::AlreadyAttached);

    // Новый взвод требует чистой сессии: снятие доводится С ОЖИДАНИЕМ, и это видно в диагностике.
    arm(&mut bench.backend, spec_60());
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.teardown_blocking_fallbacks, 1, "{probe:?}");
    assert_eq!(probe.phase, VideoPathPhase::Armed, "новый взвод действует");
    assert_eq!(probe.video_path_builds, 2, "цепочка собрана заново");
    assert!(
        log.lock().expect("log").detached,
        "прежний кодер закрыт до нового взвода"
    );
    bench.finish();
}
