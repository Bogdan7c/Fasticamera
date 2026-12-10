//! Границы команд видеопути (D1 §2) на настоящем `VulkanDisplayBackend` (RADV, headless):
//!
//! * `AttachEncoder` без взвода — отказ, ничего не взводится;
//! * `AttachEncoder` с чужим форматом — `SpecMismatch`, взведённая цепочка не трогается и не пересобирается;
//! * `Arm` во время записи — отказ, запись продолжается;
//! * `Arm` с той же спецификацией — `Applied` без пересборки; с другой — пересборка.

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

use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    EncoderAttachRequest, RecordBoundary, VideoArmSpec, VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeSinkDiagnostics, VideoProbeTargetExtent, VideoSpecMismatch,
};
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, arm, arm_spec, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };

fn bench_config() -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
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
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

fn probe(bench: &mut ViewfinderBench) -> VideoProbeSinkDiagnostics {
    bench.backend.diagnostics().viewfinder.expect("vf").video_probe
}

/// Кадр `index` стенда и тик показа.
fn show_frame(bench: &mut ViewfinderBench, index: usize) {
    offer(
        &bench.stream,
        bench.epoch,
        frame_timestamp(index),
        i64::try_from(index).expect("index") + 1,
        &bench.returned,
    );
    let _ = bench
        .backend
        .render_with_video_steps(timing(u64::try_from(index).expect("index")));
}

fn attach_command(journal: &Arc<Journal>, expected_spec: &VideoArmSpec) -> VideoProbeCommand {
    VideoProbeCommand::AttachEncoder(EncoderAttachRequest {
        surface: fake_surface(journal, 9),
        expected: expected_spec.encoder_format(),
        starts_at: RecordBoundary::from_nanos(0),
        file_orientation: expected_spec.orientation_hint().unwrap_or_default(),
    })
}

#[test]
fn attach_encoder_without_arm_is_rejected_and_arms_nothing() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 2) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    show_frame(&mut bench, 0);

    let outcome = bench
        .backend
        .apply_video_probe_command(attach_command(&journal, &spec_60()));
    assert!(
        matches!(outcome, VideoProbeCommandOutcome::Rejected { .. }),
        "{outcome:?}"
    );
    let after = probe(&mut bench);
    assert_eq!(after.phase, VideoPathPhase::Disarmed);
    assert_eq!(after.video_path_builds, 0);
    assert!(!after.active);
    show_frame(&mut bench, 1);
    assert!(
        bench.backend.read_viewfinder_image().expect("read").is_some(),
        "фото-превью живёт"
    );
    bench.finish();
}

#[test]
fn attach_encoder_with_foreign_format_reports_mismatch_and_keeps_armed_chain() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 3) else {
        return;
    };
    let journal = Arc::new(Journal::default());
    arm(&mut bench.backend, spec_60());
    show_frame(&mut bench, 0);
    let builds_before = probe(&mut bench).video_path_builds;

    let foreign = VideoArmSpec {
        fps: VideoFps::Fps30,
        ..spec_60()
    };
    let outcome = bench
        .backend
        .apply_video_probe_command(attach_command(&journal, &foreign));
    assert_eq!(
        outcome,
        VideoProbeCommandOutcome::SpecMismatch(VideoSpecMismatch {
            armed: spec_60().encoder_format(),
            requested: foreign.encoder_format(),
        })
    );
    let after = probe(&mut bench);
    assert_eq!(after.phase, VideoPathPhase::Armed, "взвод не снят");
    assert_eq!(
        after.video_path_builds, builds_before,
        "цепочка не пересобрана под чужой формат"
    );
    assert!(!after.active, "кодер не подключён");
    show_frame(&mut bench, 1);
    assert!(bench.backend.read_video_output_image().expect("read").is_some());

    video_path_rig::disarm_and_settle(&mut bench.backend);
    bench.finish();
}

#[test]
fn arm_while_recording_is_rejected_and_recording_continues() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 4) else {
        return;
    };
    let (sink, log) = RecordingSink::new(&bench.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    video_path_rig::arm_and_attach_sink(
        &mut bench.backend,
        spec_60(),
        Box::new(sink),
        RecordBoundary::from_nanos(0),
    );
    show_frame(&mut bench, 0);
    let builds_before = probe(&mut bench).video_path_builds;

    let other = VideoArmSpec {
        color_mode: VideoProbeColorMode::Hlg10,
        ..spec_60()
    };
    let outcome = bench.backend.apply_video_probe_command(VideoProbeCommand::Arm(other));
    assert!(
        matches!(outcome, VideoProbeCommandOutcome::Rejected { .. }),
        "{outcome:?}"
    );
    show_frame(&mut bench, 1);
    show_frame(&mut bench, 2);
    let after = probe(&mut bench);
    assert_eq!(after.phase, VideoPathPhase::Recording);
    assert_eq!(after.video_path_builds, builds_before);
    assert_eq!(
        after.color_mode,
        Some(VideoProbeColorMode::Sdr8),
        "спецификация записи не сменилась"
    );
    assert!(
        log.lock().expect("log").presented.len() >= 2,
        "запись продолжилась после отказа"
    );

    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(0));
    bench.finish();
}

#[test]
fn arm_with_same_spec_is_applied_without_rebuild_and_new_spec_rebuilds() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 3) else {
        return;
    };
    arm(&mut bench.backend, spec_60());
    show_frame(&mut bench, 0);
    assert_eq!(probe(&mut bench).video_path_builds, 1);

    arm(&mut bench.backend, spec_60());
    assert_eq!(
        probe(&mut bench).video_path_builds,
        1,
        "та же спецификация — без пересборки"
    );
    show_frame(&mut bench, 1);

    arm(
        &mut bench.backend,
        VideoArmSpec {
            color_mode: VideoProbeColorMode::Hlg10,
            ..spec_60()
        },
    );
    let rebuilt = probe(&mut bench);
    assert_eq!(rebuilt.video_path_builds, 2, "новая спецификация пересобирает цепочку");
    assert_eq!(rebuilt.color_mode, Some(VideoProbeColorMode::Hlg10));
    show_frame(&mut bench, 2);

    video_path_rig::disarm_and_settle(&mut bench.backend);
    assert_eq!(probe(&mut bench).phase, VideoPathPhase::Disarmed);
    bench.finish();
}
