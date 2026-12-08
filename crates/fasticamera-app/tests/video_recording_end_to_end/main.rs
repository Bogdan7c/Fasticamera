//! Сквозные хост-тесты продуктового оркестратора видеозаписи (`ProductVideoRecorder`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в интеграционных тестах паника допустима"
)]

mod audio_mov;
mod dual_cam;
mod fakes;
mod lens_zoom_flip;
mod lock_camera;
mod storage_fakes;
mod storage_usb_otg;

use std::sync::Arc;
use std::time::Duration;

use fasticamera::camera_screen_config::CameraScreenConfig;
use fasticamera::camera_service::{CameraServices, CameraUnavailable};
use fasticamera::capture_backend::CaptureWiring;
use fasticamera::event_router::{EventRouter, RouterParts};
use fasticamera::gpu_services::{GpuServices, RenderStatusSource, UnavailableDiagnostics};
use fasticamera::render_route::RenderRoute;
use fasticamera::scenario::observing::{
    PlatformFacts, RepeatOutcome, ScenarioOutput, ShellServices, StageLine, ThermalListenerReport,
};
use fasticamera::scenario::{ScenarioConfig, ScenarioReport};
use fasticamera::video_recording::{
    ProductVideoRecorder, VideoInterruptSignal, VideoStillFormatChoice, VideoStillPlatformServices, VideoStopOutcome,
};
use fasticamera::viewfinder_control::RenderControl;
use render_loop::config::RenderLoopConfig;
use render_loop::viewfinder::VideoStillKind;
use shell_contract::commands::{CommandOutcome, ShellCommands};
use shell_contract::haptics::{HapticOutcome, HapticPattern, HapticsService};
use shell_contract::still_media::ShutterSoundService;
use shell_contract::surface::{NativeSurface, SurfaceSize};
use shell_contract::thermal::ThermalStatus;
use video_contract::{
    AudioRecordingConfig, BitratePreset, LowSpaceWarningThreshold, RecordingState, StorageDestination, VideoCodec,
    VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, VideoStopReason,
    resolve_video_profile,
};
use video_output::ClockPort;

use fakes::{FakeClock, FakeRender, FakeShellPlatform, FakeStillPlatform, RecordingPlatformBridge};

#[test]
fn full_recording_lifecycle_pause_still_sound_and_haptics_ordering() {
    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let still_platform = Arc::new(FakeStillPlatform::new());
    let clock = Arc::new(FakeClock::new(1_000_000_000));

    let mut recorder = ProductVideoRecorder::new(
        bridge,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_still_services(VideoStillPlatformServices {
        media_store: Arc::clone(&still_platform) as Arc<_>,
        heif: Arc::clone(&still_platform) as Arc<_>,
        jpeg: Arc::clone(&still_platform) as Arc<_>,
    });

    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps30,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            bitrate_preset: BitratePreset::Standard,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );

    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .unwrap();
    assert_eq!(recorder.recording_state(), RecordingState::Recording);
    assert_eq!(
        platform.play(HapticPattern::SelectionTick),
        HapticOutcome::SuppressedByRecording
    );

    clock.advance_ms(1_000);
    let heif = recorder
        .trigger_video_still(VideoStillFormatChoice::Heif)
        .unwrap()
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(heif.kind, VideoStillKind::Heif);

    recorder.pause().unwrap();
    assert_eq!(recorder.recording_state(), RecordingState::Paused);
    clock.advance_ms(2_000);

    let resume = recorder.resume().unwrap();
    assert_eq!(resume.total_paused_offset_us, 2_000_000);
    assert_eq!(recorder.recording_state(), RecordingState::Recording);
    clock.advance_ms(1_500);

    let jpeg = recorder
        .trigger_video_still(VideoStillFormatChoice::Jpeg)
        .unwrap()
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(jpeg.kind, VideoStillKind::Jpeg);

    let outcome = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, render.as_ref(), Duration::from_secs(5))
        .unwrap();
    let VideoStopOutcome::Saved(saved) = outcome else {
        panic!("ожидалось Saved, получено {outcome:?}");
    };
    assert_eq!(saved.telemetry.recorded_duration_us, 2_500_000);
    assert!(saved.telemetry.is_zero_copy_clean());
    assert_eq!(still_platform.published.lock().unwrap().len(), 2);
    assert_ne!(
        platform.play(HapticPattern::SelectionTick),
        HapticOutcome::SuppressedByRecording
    );

    let ev = platform.events();
    let pos = |needle: &str| {
        ev.iter()
            .position(|e| e.starts_with(needle))
            .unwrap_or_else(|| panic!("missing {needle} in {ev:?}"))
    };
    assert!(pos("sound:video_start") < pos("encoder:open"), "{ev:?}");
    assert!(pos("fg:start") < pos("encoder:open"), "{ev:?}");
    assert!(pos("render:detach") < pos("encoder:finish"), "{ev:?}");
    assert!(pos("encoder:finish") < pos("fg:stop"), "{ev:?}");
    assert!(pos("encoder:finish") < pos("sound:video_stop"), "{ev:?}");
}

#[test]
fn low_storage_space_blocks_recording_start() {
    let platform = Arc::new(FakeShellPlatform::new(900 * 1024 * 1024));
    let bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000));

    let mut recorder = ProductVideoRecorder::new(
        bridge,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        clock,
    );
    let profile = resolve_video_profile(&VideoProfileRequest::default(), &VideoDeviceLimits::oneplus_cph2447());
    let err = recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .unwrap_err();
    assert!(err.contains("места") || err.contains("Space"), "{err}");
    assert!(!platform.events().iter().any(|e| e == "encoder:open"));
}

#[test]
fn event_router_paused_signals_lifecycle_interrupt_for_autosave() {
    use render_loop::mailbox::InboxDelivery;
    use shell_contract::diagnostics::{ShellCounters, ShellDiagnostics};
    use shell_contract::event::ShellEvent;
    use shell_contract::event_queue::{ShellQueueConfig, shell_event_channel};
    use shell_contract::gravity::GravitySubscription;
    use shell_contract::motion::{
        GyroRequest, GyroSubscription, MotionSource, OrientationSubscription, SensorRate, SensorSourceError,
    };
    use shell_contract::operator_prompt::OperatorPromptService;
    use shell_contract::power::{PowerSampling, PowerSamplingRequest, PowerSource, PowerSourceError};
    use shell_contract::surface::{SurfaceGeneration, SurfaceReleaseRequest};
    use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError};
    use shell_contract::thermal_policy::{ThermalPolicy, ThermalPolicyConfig};
    use shell_contract::vsync::{VsyncSource, VsyncSourceError, VsyncSubscription};

    struct DummyShell;
    impl ShellDiagnostics for DummyShell {
        fn counters(&self) -> ShellCounters {
            ShellCounters::default()
        }
    }
    impl MotionSource for DummyShell {
        fn start_gyro(&self, _: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
            Err(SensorSourceError::SensorAbsent { sensor: "gyro" })
        }
        fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
            Err(SensorSourceError::SensorAbsent { sensor: "orientation" })
        }
        fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
            Err(SensorSourceError::SensorAbsent { sensor: "gravity" })
        }
    }
    impl ThermalSource for DummyShell {
        fn current_status(&self) -> Result<ThermalStatus, ThermalSourceError> {
            Ok(ThermalStatus::None)
        }
        fn headroom(&self, _: HeadroomForecast) -> ThermalHeadroom {
            ThermalHeadroom::Measured(0.4)
        }
    }
    impl VsyncSource for DummyShell {
        fn start_vsync(&self) -> Result<VsyncSubscription, VsyncSourceError> {
            Err(VsyncSourceError::NoLooper)
        }
    }
    impl PowerSource for DummyShell {
        fn start_sampling(&self, _: PowerSamplingRequest) -> Result<PowerSampling, PowerSourceError> {
            Err(PowerSourceError::Unavailable {
                reason: "не нужно в тесте".to_owned(),
            })
        }
    }
    impl PlatformFacts for DummyShell {
        fn thermal_listener(&self) -> ThermalListenerReport {
            ThermalListenerReport::Registered
        }
        fn has_vibrator(&self) -> bool {
            true
        }
    }
    impl OperatorPromptService for DummyShell {
        fn show(&self, _: &shell_contract::operator_prompt::OperatorPrompt) -> CommandOutcome {
            CommandOutcome::Queued
        }
        fn clear(&self) -> CommandOutcome {
            CommandOutcome::Queued
        }
    }

    struct DummyRoute;
    impl RenderRoute for DummyRoute {
        fn surface_created(&mut self, _: NativeSurface) -> InboxDelivery {
            InboxDelivery::Delivered
        }
        fn surface_changed(&mut self, _: SurfaceGeneration, _: SurfaceSize) -> InboxDelivery {
            InboxDelivery::Delivered
        }
        fn surface_destroyed(&mut self, _: SurfaceReleaseRequest) -> InboxDelivery {
            InboxDelivery::Delivered
        }
        fn paused(&mut self) -> InboxDelivery {
            InboxDelivery::Delivered
        }
        fn resumed(&mut self) -> InboxDelivery {
            InboxDelivery::Delivered
        }
    }

    struct DummyOutput;
    impl ScenarioOutput for DummyOutput {
        fn stage(&mut self, _: StageLine) {}
        fn result(&mut self, _: ScenarioReport) {}
        fn repeat_last_result(&mut self) -> RepeatOutcome {
            RepeatOutcome::NothingToRepeat
        }
    }

    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let dummy = Arc::new(DummyShell);
    let (sender, events) = shell_event_channel(ShellQueueConfig::default()).unwrap();
    let policy = Arc::new(ThermalPolicy::new(ThermalPolicyConfig::default()).unwrap());
    let interrupt = VideoInterruptSignal::new();

    let (mut router, _starter) = EventRouter::new(RouterParts {
        events,
        services: ShellServices {
            commands: Arc::clone(&platform) as Arc<_>,
            haptics: Arc::clone(&platform) as Arc<_>,
            operator_prompt: Arc::clone(&dummy) as Arc<_>,
            motion: Arc::clone(&dummy) as Arc<_>,
            thermal: Arc::clone(&dummy) as Arc<_>,
            diagnostics: Arc::clone(&dummy) as Arc<_>,
            vsync: Arc::clone(&dummy) as Arc<_>,
            facts: Arc::clone(&dummy) as Arc<_>,
            power: Arc::clone(&dummy) as Arc<_>,
            video_probe: None,
            video_recorder: Some(bridge),
            audio_capture: None,
            shutter_sound: Some(Arc::clone(&platform) as Arc<_>),
            video_still: None,
            saf_storage: None,
        },
        thermal_policy: policy,
        scenario_config: ScenarioConfig::default(),
        gyro_request: GyroRequest {
            rate: SensorRate::new(std::num::NonZeroU32::new(400).unwrap()),
            retained: Duration::from_secs(1),
        },
        output: Box::new(DummyOutput),
        route: Box::new(DummyRoute),
        gpu: GpuServices::new(
            Arc::clone(&render) as Arc<dyn RenderStatusSource>,
            Arc::new(UnavailableDiagnostics::new("unused")),
            RenderLoopConfig::default(),
            Arc::clone(&render) as Arc<dyn RenderControl>,
        ),
        camera: CameraServices::unavailable(
            CameraUnavailable {
                reason: "no-op".to_owned(),
            }
            .reason,
            Default::default(),
        ),
        camera_screen: CameraScreenConfig::default(),
        capture: CaptureWiring::Fake,
        look: None,
        settings: None,
    });
    router.set_video_interrupt(Some(interrupt.clone()));

    let sent = sender.send(ShellEvent::Paused);
    assert_eq!(sent, shell_contract::event_queue::SendOutcome::Delivered);
    router.step(Duration::from_millis(20));

    assert_eq!(interrupt.take(), Some(VideoStopReason::LifecycleInterrupted));
}

#[test]
fn stabilization_wiring_sets_look_ahead_3_passes_attach_config_and_restores_on_stop_or_reject() {
    use fasticamera::viewfinder_pacing_control::LocalLookAhead;
    use video_contract::{HorizonBehavior, StabilizationMode};
    use video_stabilization::{HorizonLevelingCropPolicy, OisCompensationMode};

    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(2_000_000_000));
    let look_ahead = Arc::new(LocalLookAhead::new(0));

    let mut recorder = ProductVideoRecorder::new(
        Arc::clone(&bridge) as Arc<_>,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_look_ahead_control(Arc::clone(&look_ahead) as Arc<_>)
    .with_ois_mode(OisCompensationMode::HybridWithOis);

    let horizon_4k = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::Uhd4K,
            fps: VideoFps::Fps60,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            stabilization: StabilizationMode::Horizon,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );

    recorder
        .start(
            &horizon_4k,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect("start stabilized 4K60 recording");

    assert_eq!(look_ahead.frames(), 3);
    let attached = render
        .last_attach_stabilization
        .lock()
        .unwrap()
        .expect("Attach must be recorded")
        .expect("Horizon mode must send attach stabilization config");
    assert_eq!(attached.mode, StabilizationMode::Horizon);
    assert_eq!(attached.look_ahead_frames, 3);
    assert_eq!(attached.horizon_behavior, HorizonBehavior::Leveling);
    assert_eq!(attached.ois_mode, OisCompensationMode::HybridWithOis);
    assert_eq!(attached.horizon_crop_policy, HorizonLevelingCropPolicy::FixedScale);

    let outcome = recorder
        .stop_and_finalize(
            VideoStopReason::UserStopped,
            render.as_ref(),
            Duration::from_millis(200),
        )
        .expect("finalize recording");
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)));
    assert_eq!(look_ahead.frames(), 0);

    // При отказе Attach от рендера look-ahead должен немедленно откатиться в 0.
    recorder.reset_to_idle().expect("reset recorder to idle");
    render.reject_attach.store(true, std::sync::atomic::Ordering::SeqCst);
    let err = recorder
        .start(
            &horizon_4k,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect_err("rejected Attach must fail start");
    assert!(err.contains("RenderGone"));
    assert_eq!(look_ahead.frames(), 0);
}

#[test]
fn recording_switches_three_a_profile_to_video_and_restores_on_stop_or_reject() {
    use camera_android::BackendDiagnostics;
    use camera_contract::fixtures::oneplus11_visible_cameras;
    use camera_contract::three_a::ThreeAProfile;
    use camera_core::fake::FakeBackendControl;
    use fasticamera::camera_config::CameraConfig;
    use fasticamera::camera_wiring::{CameraBackendParts, start_camera};
    use fasticamera::raw_stream_services::RawStreamServices;
    use video_contract::StabilizationMode;

    let control = FakeBackendControl::new();
    control.set_cameras(oneplus11_visible_cameras());
    let camera_services = start_camera(
        &CameraConfig::default(),
        CameraBackendParts {
            factory: control.factory(),
            diagnostics: Arc::new(BackendDiagnostics::new(4)),
            raw_stream: RawStreamServices::detached(),
        },
    );
    let camera = camera_services.running().expect("engine started").handle().clone();
    assert_eq!(camera.status().three_a.profile, ThreeAProfile::Photo);

    let platform = Arc::new(FakeShellPlatform::new(10 * 1024 * 1024 * 1024));
    let bridge = Arc::new(RecordingPlatformBridge(Arc::clone(&platform)));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(3_000_000_000));

    let mut recorder = ProductVideoRecorder::new(
        Arc::clone(&bridge) as Arc<_>,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_camera(camera.clone());

    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps60,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            stabilization: StabilizationMode::Off,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    let wait = Duration::from_secs(2);

    // 1) Старт из Photo переключает 3A-профиль в Video.
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect("start recording");
    assert!(
        camera
            .wait_until_status(wait, |s| s.three_a.profile == ThreeAProfile::Video)
            .is_some(),
        "recording start must switch 3A profile to Video"
    );

    // 2) Обычная остановка возвращает Photo.
    let outcome = recorder
        .stop_and_finalize(
            VideoStopReason::UserStopped,
            render.as_ref(),
            Duration::from_millis(200),
        )
        .expect("finalize");
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)));
    assert!(
        camera
            .wait_until_status(wait, |s| s.three_a.profile == ThreeAProfile::Photo)
            .is_some(),
        "recording stop must restore previous Photo profile"
    );

    // 3) Отказ Attach возвращает Photo, несмотря на ошибку старта.
    recorder.reset_to_idle().expect("reset recorder");
    render.reject_attach.store(true, std::sync::atomic::Ordering::SeqCst);
    let err = recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect_err("rejected Attach must fail");
    assert!(err.contains("RenderGone"));
    assert!(
        camera
            .wait_until_status(wait, |s| s.three_a.profile == ThreeAProfile::Photo)
            .is_some(),
        "rejected Attach must restore previous Photo profile"
    );

    // 4) Если камера уже была в Video до старта, стоп не должен сбрасывать её в Photo.
    render.reject_attach.store(false, std::sync::atomic::Ordering::SeqCst);
    recorder.reset_to_idle().expect("reset recorder");
    camera
        .set_three_a_profile(ThreeAProfile::Video)
        .expect("preset Video profile");
    assert!(
        camera
            .wait_until_status(wait, |s| s.three_a.profile == ThreeAProfile::Video)
            .is_some()
    );
    recorder
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
            None,
        )
        .expect("start recording with pre-existing Video profile");
    let outcome = recorder
        .stop_and_finalize(
            VideoStopReason::UserStopped,
            render.as_ref(),
            Duration::from_millis(200),
        )
        .expect("finalize");
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)));
    assert_eq!(camera.status().three_a.profile, ThreeAProfile::Video);
}
