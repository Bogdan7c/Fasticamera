//! Сквозные GPU-тесты правок видеопути FixB2 на настоящем `VulkanDisplayBackend` (RADV, headless):
//! * потеря кодера при пересоздании рисовальщика во время записи видна приложению отдельным исходом
//!   `EncoderLost`, а не сливается с обычным отсоединением.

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

use std::sync::Arc;
use std::time::Duration;

use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    EncoderLossCause, RecordBoundary, VideoArmSpec, VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeTargetExtent,
};
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, arm_and_attach_sink, arm_spec};
use viewfinder_rig::{SURFACE_SIZE, ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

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

/// Пересоздание рисовальщика камеры во время записи (surface ушла и пришла): сессия новая, взвод восстановлен, а
/// кодер потерян. Это не стоп: приложение узнаёт о потере исходом `EncoderLost{PainterRebuilt}` на свою команду
/// `DetachEncoder` и диагностикой, а не обычным `NothingToDetach`.
#[test]
fn painter_rebuilt_during_recording_reports_encoder_lost_distinct_from_a_normal_detach() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 8) else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(frame_timestamp(0)),
    );
    for index in 0..4 {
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
    let written_before = log.lock().expect("log").presented.len();
    assert!(written_before > 0, "кадры дошли до кодера до потери");

    // Surface ушла и пришла: рисовальщик пересоздан во время записи.
    assert!(bench.backend.detach().is_some());
    let journal = Arc::new(Journal::default());
    bench
        .backend
        .attach(fake_surface(&journal, 9), SURFACE_SIZE)
        .expect("surface again");

    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.encoders_lost, 1, "{probe:?}");
    let loss = probe.last_encoder_loss.expect("потеря кодера в диагностике");
    assert_eq!(loss.cause, EncoderLossCause::PainterRebuilt);
    assert!(
        loss.last_written_sensor_ts_ns.is_some(),
        "в потере указана метка последнего записанного кадра"
    );
    assert_eq!(probe.phase, VideoPathPhase::Armed, "взвод восстановлен, кодера нет");
    assert!(log.lock().expect("log").detached, "приёмник ушедшей сессии отпущен");

    // Стоп по команде приложения: кодера нет, но это потеря, а не «нечего отсоединять».
    let stop = VideoProbeCommand::DetachEncoder {
        ends_at: RecordBoundary::from_nanos(frame_timestamp(100)),
    };
    assert_eq!(
        bench.backend.apply_video_probe_command(stop),
        VideoProbeCommandOutcome::EncoderLost(loss)
    );
    // Потеря сообщена один раз: дальше — обычное «нечего отсоединять».
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::DetachEncoder {
                ends_at: RecordBoundary::from_nanos(frame_timestamp(100)),
            }),
        VideoProbeCommandOutcome::NothingToDetach
    );
    video_path_rig::disarm_and_settle(&mut bench.backend);
    bench.finish();
}

/// Обычный стоп (команда `DetachEncoder` и хвост) потерей кодера не считается.
#[test]
fn normal_stop_is_not_an_encoder_loss() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 8) else {
        return;
    };
    let (sink, _log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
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
    video_path_rig::stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(2)));
    let probe = bench.backend.diagnostics().viewfinder.expect("vf").video_probe;
    assert_eq!(probe.encoders_lost, 0, "{probe:?}");
    assert_eq!(probe.last_encoder_loss, None);
    bench.finish();
}
