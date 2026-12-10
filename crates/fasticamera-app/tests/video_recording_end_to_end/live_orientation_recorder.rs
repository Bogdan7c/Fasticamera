//! Исходы пересылки живой ориентации на уровне рекордера (G3-D): отсутствие взвода, живая стабилизация, недоставка,
//! замороженная запись. Рекордер настоящий, рендер — фейк, который считает команды и отвечает как настоящий.
//!
//! Взвод без камеры делает разовая запись (`start`): она взводит путь по профилю и подключает кодер, поэтому тест видит
//! оба состояния — взведено до записи не получится без камеры, зато «кодер подключён» и «путь снят после стопа» есть.

use std::sync::Arc;
use std::time::Duration;

use fasticamera::video_recording::{
    LiveOrientationCounters, LiveOrientationOutcome, ProductVideoRecorder, SendPhase, VideoStopOutcome,
};
use fasticamera::viewfinder_control::{ControlDelivery, RenderControl};
use render_loop::viewfinder::{VideoProbeChainMode, VideoProbeCommandKind, VideoProbeCommandOutcome};
use shell_contract::commands::ShellCommands;
use shell_contract::haptics::HapticsService;
use shell_contract::still_media::ShutterSoundService;
use video_contract::{
    AudioRecordingConfig, LowSpaceWarningThreshold, ResolvedVideoProfile, StabilizationMode, StorageDestination,
    VideoDeviceLimits, VideoProfileRequest, VideoStopReason, resolve_video_profile,
};
use video_output::ClockPort;
use video_stabilization::VideoOrientationHint;

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform, RecordingPlatformBridge};

struct Rig {
    recorder: ProductVideoRecorder,
    render: Arc<FakeRender>,
}

fn rig() -> Rig {
    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(2_000_000_000));
    let recorder = ProductVideoRecorder::new(
        Arc::clone(&bridge) as Arc<_>,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    );
    Rig { recorder, render }
}

fn profile(stabilization: StabilizationMode) -> ResolvedVideoProfile {
    resolve_video_profile(
        &VideoProfileRequest {
            stabilization,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    )
}

/// Разовая запись с контейнерной ориентацией `container_degrees`: путь взведён, кодер подключён.
fn start_recording(rig: &mut Rig, stabilization: StabilizationMode, container_degrees: u16) {
    rig.recorder
        .start(
            &profile(stabilization),
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            container_degrees,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect("запись пошла");
}

fn live_commands(rig: &Rig) -> usize {
    rig.render
        .video_command_count(VideoProbeCommandKind::SetLiveOrientation)
}

fn stop(rig: &mut Rig) {
    let outcome = rig
        .recorder
        .stop_and_finalize(
            VideoStopReason::UserStopped,
            rig.render.as_ref(),
            Duration::from_millis(200),
        )
        .expect("стоп");
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)));
}

#[test]
fn without_an_armed_path_nothing_is_sent_and_the_skip_is_counted() {
    let mut rig = rig();
    assert_eq!(
        rig.recorder.set_live_orientation(VideoOrientationHint::Landscape0),
        LiveOrientationOutcome::NotArmed
    );
    assert_eq!(live_commands(&rig), 0);
    assert_eq!(
        rig.recorder.live_orientation_counters(),
        LiveOrientationCounters {
            skipped_not_armed: 1,
            ..LiveOrientationCounters::default()
        }
    );
}

#[test]
fn the_attached_encoder_freezes_the_top_so_the_file_orientation_needs_no_command_and_other_values_are_deferred() {
    let mut rig = rig();
    start_recording(&mut rig, StabilizationMode::Standard, 90);
    assert_eq!(
        rig.render.attach_file_orientations.lock().unwrap().clone(),
        vec![VideoOrientationHint::Portrait90]
    );

    // «Верх» рендера — ориентация файла: её повтор команд не рождает.
    assert_eq!(
        rig.recorder.set_live_orientation(VideoOrientationHint::Portrait90),
        LiveOrientationOutcome::Unchanged
    );
    assert_eq!(live_commands(&rig), 0);

    // Другая ориентация уходит рендеру, и тот откладывает её (не применяет и не отказывает).
    assert_eq!(
        rig.recorder.set_live_orientation(VideoOrientationHint::Landscape0),
        LiveOrientationOutcome::Sent(SendPhase::DuringRecording)
    );
    assert_eq!(
        rig.render.live_orientations.lock().unwrap().clone(),
        vec![(
            VideoOrientationHint::Landscape0,
            VideoProbeCommandOutcome::DeferredWhileRecording
        )]
    );
    assert_eq!(
        rig.recorder.set_live_orientation(VideoOrientationHint::Landscape0),
        LiveOrientationOutcome::Unchanged,
        "то же значение второй раз не уходит"
    );
    assert_eq!(live_commands(&rig), 1);
    let counters = rig.recorder.live_orientation_counters();
    assert_eq!(counters.sent_during_recording, 1);
    assert_eq!(
        counters.sent_preview_only, 0,
        "отправленное в записи не смешано с отправленным в покое"
    );
    assert_eq!(counters.skipped_unchanged, 2);

    // Разовая запись снимает путь со стопом: пересылать снова некуда.
    stop(&mut rig);
    assert_eq!(
        rig.recorder.set_live_orientation(VideoOrientationHint::Portrait90),
        LiveOrientationOutcome::NotArmed
    );
}

#[test]
fn a_path_without_stabilization_is_its_own_outcome_and_nothing_reaches_the_render() {
    let mut rig = rig();
    start_recording(&mut rig, StabilizationMode::Off, 90);
    assert_eq!(
        rig.recorder.set_live_orientation(VideoOrientationHint::Landscape0),
        LiveOrientationOutcome::NoStabilization
    );
    assert_eq!(live_commands(&rig), 0);
    let counters = rig.recorder.live_orientation_counters();
    assert_eq!(counters.skipped_no_stabilization, 1);
    assert_eq!(counters.sent_during_recording + counters.sent_preview_only, 0);
    stop(&mut rig);
}

#[test]
fn an_undelivered_orientation_is_reported_once_and_not_retried_until_it_changes() {
    let mut rig = rig();
    start_recording(&mut rig, StabilizationMode::Standard, 90);
    rig.render
        .make_undeliverable(Some(VideoProbeCommandKind::SetLiveOrientation));

    let first = rig.recorder.set_live_orientation(VideoOrientationHint::Landscape0);
    assert_eq!(
        first,
        LiveOrientationOutcome::NotDelivered {
            delivery: ControlDelivery::RenderGone
        }
    );
    for _ in 0..5 {
        assert_eq!(
            rig.recorder.set_live_orientation(VideoOrientationHint::Landscape0),
            LiveOrientationOutcome::Unchanged,
            "недоставленное значение не штормит повторами"
        );
    }
    // Рендер ожил: та же ориентация по-прежнему не повторяется сама, а смена — новая попытка и доходит.
    rig.render.make_undeliverable(None);
    assert_eq!(
        rig.recorder.set_live_orientation(VideoOrientationHint::Landscape0),
        LiveOrientationOutcome::Unchanged
    );
    assert_eq!(
        rig.recorder
            .set_live_orientation(VideoOrientationHint::ReversePortrait270),
        LiveOrientationOutcome::Sent(SendPhase::DuringRecording)
    );
    let counters = rig.recorder.live_orientation_counters();
    assert_eq!(counters.not_delivered, 1);
    assert_eq!(counters.sent_during_recording, 1);
    assert_eq!(counters.skipped_unchanged, 6);
    assert_eq!(live_commands(&rig), 1, "рендеру дошла ровно одна команда");
    stop(&mut rig);
}

#[test]
fn after_the_encoder_attaches_the_rendered_top_is_the_file_orientation_not_the_arm_orientation() {
    use camera_contract::ids::LensFacing;
    use fasticamera::video_recording::{
        ArmLifetime, CameraSetup, DualCamRequest, RecordingStartParams, VideoArmRequest,
    };
    use settings_contract::Mp4MuxerBackend;
    use video_contract::{StabilizationSettings, VideoSourceFrame};

    let mut rig = rig();
    // Путь взведён «портретом», а контейнер файла по нажатию записи получил «перевёрнутый ландшафт» (телефон
    // повернули между взводом и нажатием, а живая ориентация рендеру не дошла).
    let arm = VideoArmRequest {
        profile: profile(StabilizationMode::Standard),
        stabilization: StabilizationSettings::default(),
        orientation: VideoOrientationHint::Portrait90,
        facing: LensFacing::Back,
        dual_cam: DualCamRequest::Off,
        chain_mode: VideoProbeChainMode::UnifiedVideoIsp,
        source_frame: VideoSourceFrame::MatchesFile,
        setup: CameraSetup::VideoMode,
        lifetime: ArmLifetime::UntilRecordingStops,
    };
    rig.recorder
        .start_one_shot(
            &arm,
            RecordingStartParams {
                destination: StorageDestination::DefaultMediaStore,
                warning_threshold: LowSpaceWarningThreshold::Gb5,
                orientation_hint_degrees: 180,
                audio_config: AudioRecordingConfig::default(),
                mp4_muxer: Mp4MuxerBackend::SystemMediaMuxer,
                target_override: None,
            },
        )
        .expect("запись пошла");
    assert_eq!(
        rig.render.attach_file_orientations.lock().unwrap().clone(),
        vec![VideoOrientationHint::ReverseLandscape180]
    );

    // У рендера теперь «верх» файла: он не требует команды, а прежний «верх» взвода — требует (он ДРУГОЙ).
    assert_eq!(
        rig.recorder
            .set_live_orientation(VideoOrientationHint::ReverseLandscape180),
        LiveOrientationOutcome::Unchanged
    );
    assert_eq!(
        rig.recorder.set_live_orientation(VideoOrientationHint::Portrait90),
        LiveOrientationOutcome::Sent(SendPhase::DuringRecording)
    );
    stop(&mut rig);
}
