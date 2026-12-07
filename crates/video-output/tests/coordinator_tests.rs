//! Модульные и сценарийные тесты координатора видеозаписи на ПК с fake-портами.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в интеграционных тестах паника допустима"
)]

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shell_contract::clock::BoottimeNanos;
use shell_contract::surface::{NativeSurface, PlatformWindow, SurfaceGeneration};
use shell_contract::thermal::ThermalStatus;
use video_contract::{
    AudioRecordingConfig, BitratePreset, ContainerFormat, LowSpaceWarningThreshold, SegmentMaxBytes, SegmentPolicy,
    SpaceStatus, StorageDestination, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest,
    VideoResolution, VideoStopReason, resolve_video_profile,
};
use video_output::ports::{
    ActiveVideoEncoder, AudioGuardMode, ClockPort, ContainerSinkError, ContainerTrackKind, EncodedPacket,
    EncoderFinishStats, EncoderHealth, EncoderPauseState, InMemoryContainerSink, LifecycleGuardPort, StoragePortError,
    VideoContainerSink, VideoEncoderPort, VideoEncoderPortError, VideoSessionOpenRequest,
};
use video_output::{
    CoordinatorAction, CoordinatorError, CoordinatorPhase, PauseTimeline, RenderPauseDirective, TimestampMapping,
    VideoRecordingCoordinator,
};

struct FakeClock {
    now_ns: AtomicI64,
}

impl FakeClock {
    fn new(start_ns: i64) -> Self {
        Self {
            now_ns: AtomicI64::new(start_ns),
        }
    }

    fn advance(&self, delta: Duration) {
        self.now_ns.fetch_add(delta.as_nanos() as i64, Ordering::SeqCst);
    }

    fn now(&self) -> BoottimeNanos {
        BoottimeNanos::from_nanos(self.now_ns.load(Ordering::SeqCst))
    }
}

impl ClockPort for FakeClock {
    fn now_boottime(&self) -> BoottimeNanos {
        self.now()
    }
}

#[derive(Default)]
struct FakeGuardState {
    active: AtomicBool,
    begin_calls: AtomicU64,
    end_calls: AtomicU64,
    end_after_finish: AtomicBool,
    finish_completed: AtomicBool,
}

struct FakeLifecycleGuard {
    state: Arc<FakeGuardState>,
}

impl LifecycleGuardPort for FakeLifecycleGuard {
    fn begin_recording_guard(&self, _audio: AudioGuardMode) {
        self.state.active.store(true, Ordering::SeqCst);
        self.state.begin_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn end_recording_guard(&self) {
        // Инвариант A2: охранник живучести должен сниматься ПОСЛЕ финализации контейнера.
        if self.state.finish_completed.load(Ordering::SeqCst) {
            self.state.end_after_finish.store(true, Ordering::SeqCst);
        }
        self.state.active.store(false, Ordering::SeqCst);
        self.state.end_calls.fetch_add(1, Ordering::SeqCst);
    }
}

struct FakeSurfaceWindow;

impl PlatformWindow for FakeSurfaceWindow {
    fn raw_window(&self) -> std::ptr::NonNull<std::ffi::c_void> {
        std::ptr::NonNull::dangling()
    }
}

struct FakeEncoderPort {
    free_bytes: AtomicU64,
    usb_disconnected: AtomicBool,
    fail_open: AtomicBool,
    fail_finalize: AtomicBool,
    no_surface: AtomicBool,
    mid_stream_failure: Mutex<Option<EncoderHealth>>,
    pause_events: Mutex<Vec<EncoderPauseState>>,
    finish_calls: AtomicU64,
    abort_calls: AtomicU64,
    guard_state: Arc<FakeGuardState>,
}

impl FakeEncoderPort {
    fn new(free_bytes: u64, guard_state: Arc<FakeGuardState>) -> Self {
        Self {
            free_bytes: AtomicU64::new(free_bytes),
            usb_disconnected: AtomicBool::new(false),
            fail_open: AtomicBool::new(false),
            fail_finalize: AtomicBool::new(false),
            no_surface: AtomicBool::new(false),
            mid_stream_failure: Mutex::new(None),
            pause_events: Mutex::new(Vec::new()),
            finish_calls: AtomicU64::new(0),
            abort_calls: AtomicU64::new(0),
            guard_state,
        }
    }
}

struct FakeActiveEncoder {
    surface: Option<NativeSurface>,
    port: Arc<FakeEncoderPort>,
}

impl ActiveVideoEncoder for FakeActiveEncoder {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.surface.take()
    }

    fn set_paused(&mut self, state: EncoderPauseState) {
        self.port.pause_events.lock().expect("lock").push(state);
    }

    fn poll_health(&self) -> EncoderHealth {
        self.port
            .mid_stream_failure
            .lock()
            .expect("lock")
            .clone()
            .unwrap_or(EncoderHealth::Running)
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<EncoderFinishStats, VideoEncoderPortError> {
        self.port.finish_calls.fetch_add(1, Ordering::SeqCst);
        self.port.guard_state.finish_completed.store(true, Ordering::SeqCst);
        if self.port.fail_finalize.load(Ordering::SeqCst) {
            return Err(VideoEncoderPortError::FinalizeFailed {
                reason: "mock muxer stop failure".to_owned(),
            });
        }
        Ok(EncoderFinishStats {
            media_uri: Some("content://media/external/video/media/42".to_owned()),
            file_path: None,
            file_size_bytes: 12_345_678,
            encoded_video_frames: 180,
            encoded_audio_frames: 140,
            container_finalized: true,
        })
    }

    fn abort(self: Box<Self>) {
        self.port.abort_calls.fetch_add(1, Ordering::SeqCst);
    }
}

impl VideoEncoderPort for FakeEncoderPort {
    fn available_space_bytes(&self, _destination: &StorageDestination) -> Result<u64, StoragePortError> {
        if self.usb_disconnected.load(Ordering::SeqCst) {
            return Err(StoragePortError::UsbDisconnected);
        }
        Ok(self.free_bytes.load(Ordering::SeqCst))
    }

    fn open(&self, _request: &VideoSessionOpenRequest) -> Result<Box<dyn ActiveVideoEncoder>, VideoEncoderPortError> {
        if self.fail_open.load(Ordering::SeqCst) {
            return Err(VideoEncoderPortError::StartFailed {
                reason: "mock codec configure failed".to_owned(),
            });
        }
        let surface = if self.no_surface.load(Ordering::SeqCst) {
            None
        } else {
            Some(NativeSurface::new(
                SurfaceGeneration::new(1),
                Box::new(FakeSurfaceWindow),
            ))
        };
        Ok(Box::new(FakeActiveEncoder {
            surface,
            port: Arc::new(FakeEncoderPort {
                free_bytes: AtomicU64::new(self.free_bytes.load(Ordering::SeqCst)),
                usb_disconnected: AtomicBool::new(self.usb_disconnected.load(Ordering::SeqCst)),
                fail_open: AtomicBool::new(false),
                fail_finalize: AtomicBool::new(self.fail_finalize.load(Ordering::SeqCst)),
                no_surface: AtomicBool::new(false),
                mid_stream_failure: Mutex::new(self.mid_stream_failure.lock().expect("lock").clone()),
                pause_events: Mutex::new(Vec::new()),
                finish_calls: AtomicU64::new(0),
                abort_calls: AtomicU64::new(0),
                guard_state: Arc::clone(&self.guard_state),
            }),
        }))
    }
}

struct SharedFakeEncoderPort(Arc<FakeEncoderPort>);

impl VideoEncoderPort for SharedFakeEncoderPort {
    fn available_space_bytes(&self, destination: &StorageDestination) -> Result<u64, StoragePortError> {
        self.0.available_space_bytes(destination)
    }

    fn open(&self, request: &VideoSessionOpenRequest) -> Result<Box<dyn ActiveVideoEncoder>, VideoEncoderPortError> {
        if self.0.fail_open.load(Ordering::SeqCst) {
            return Err(VideoEncoderPortError::StartFailed {
                reason: "mock codec configure failed".to_owned(),
            });
        }
        let _ = request;
        let surface = if self.0.no_surface.load(Ordering::SeqCst) {
            None
        } else {
            Some(NativeSurface::new(
                SurfaceGeneration::new(1),
                Box::new(FakeSurfaceWindow),
            ))
        };
        Ok(Box::new(FakeActiveEncoder {
            surface,
            port: Arc::clone(&self.0),
        }))
    }
}

fn default_profile() -> video_contract::ResolvedVideoProfile {
    let request = VideoProfileRequest {
        resolution: VideoResolution::Uhd4K,
        fps: VideoFps::Fps60,
        codec: VideoCodec::Hevc,
        color: VideoColorProfile::Sdr8Rec709,
        bitrate_preset: BitratePreset::Standard,
        ..VideoProfileRequest::default()
    };
    resolve_video_profile(&request, &VideoDeviceLimits::oneplus_cph2447())
}

fn setup_coordinator(
    free_bytes: u64,
) -> (
    VideoRecordingCoordinator,
    Arc<FakeEncoderPort>,
    Arc<FakeClock>,
    Arc<FakeGuardState>,
) {
    let guard_state = Arc::new(FakeGuardState::default());
    let encoder_port = Arc::new(FakeEncoderPort::new(free_bytes, Arc::clone(&guard_state)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let guard = Arc::new(FakeLifecycleGuard {
        state: Arc::clone(&guard_state),
    });
    let coordinator = VideoRecordingCoordinator::new(
        Arc::new(SharedFakeEncoderPort(Arc::clone(&encoder_port))),
        Arc::clone(&clock) as Arc<dyn ClockPort>,
        guard,
    );
    (coordinator, encoder_port, clock, guard_state)
}

#[test]
fn start_pause_two_seconds_resume_stop_keeps_monotonic_pts_and_exact_active_duration() {
    let (mut coord, port, clock, guard) = setup_coordinator(20 * 1_073_741_824);
    let profile = default_profile();

    let _surface = coord
        .start(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            AudioRecordingConfig::default(),
        )
        .expect("start succeeds");
    assert_eq!(coord.phase(), &CoordinatorPhase::Recording);
    assert!(guard.active.load(Ordering::SeqCst));

    let mut timeline = PauseTimeline::new();
    timeline.start(clock.now());
    let mut emitted_pts = Vec::new();

    // 1.5 s активной записи.
    for step in 1..=3 {
        clock.advance(Duration::from_millis(500));
        if let TimestampMapping::Adjusted(ts) = timeline.map_video_timestamp_ns(clock.now()) {
            emitted_pts.push(ts.as_nanos());
        } else {
            panic!("frame {step} must be emitted");
        }
    }

    // Пауза на 2 секунды.
    let pause_outcome = coord.pause().expect("pause succeeds");
    assert_eq!(pause_outcome.render, RenderPauseDirective::Pause);
    timeline.pause(clock.now()).expect("timeline pause");
    assert_eq!(coord.phase(), &CoordinatorPhase::Paused);

    clock.advance(Duration::from_secs(2));
    assert_eq!(
        timeline.map_video_timestamp_ns(clock.now()),
        TimestampMapping::PausedDrop
    );

    // Возобновление и ещё 1.0 s активной записи.
    let resume_outcome = coord.resume().expect("resume succeeds");
    let offset_ns = timeline.resume(clock.now()).expect("timeline resume");
    assert_eq!(
        resume_outcome.render,
        RenderPauseDirective::Resume {
            paused_offset_ns: offset_ns
        }
    );
    assert_eq!(offset_ns, 2_000_000_000);

    clock.advance(Duration::from_millis(500));
    let after_resume_1 = match timeline.map_video_timestamp_ns(clock.now()) {
        TimestampMapping::Adjusted(ts) => ts.as_nanos(),
        other => panic!("unexpected mapping after resume: {other:?}"),
    };
    clock.advance(Duration::from_millis(500));
    let after_resume_2 = match timeline.map_video_timestamp_ns(clock.now()) {
        TimestampMapping::Adjusted(ts) => ts.as_nanos(),
        other => panic!("unexpected mapping after resume 2: {other:?}"),
    };
    emitted_pts.extend([after_resume_1, after_resume_2]);

    // PTS строго монотонен, шаг через паузу ровно 500 мс (2 с паузы вычтены).
    assert_eq!(after_resume_1 - emitted_pts[2], 500_000_000);
    assert!(emitted_pts.windows(2).all(|w| w[1] > w[0]));

    coord.note_render_stats(180, 0, 0, 0);
    let phase = coord
        .finalize_after_render_detach(VideoStopReason::UserStopped, Duration::from_secs(5))
        .expect("finalize succeeds");
    match phase {
        CoordinatorPhase::Saved(saved) => {
            assert_eq!(saved.telemetry.recorded_duration_us, 2_500_000);
            assert!(saved.telemetry.is_zero_copy_clean());
            assert_eq!(
                saved.media_uri.as_deref(),
                Some("content://media/external/video/media/42")
            );
        }
        other => panic!("expected Saved, got {other:?}"),
    }
    assert_eq!(port.finish_calls.load(Ordering::SeqCst), 1);
    assert!(!guard.active.load(Ordering::SeqCst));
    assert!(guard.end_after_finish.load(Ordering::SeqCst));
    assert_eq!(
        port.pause_events.lock().expect("lock").as_slice(),
        &[
            EncoderPauseState::Paused,
            EncoderPauseState::Recording {
                total_paused_offset_ns: 2_000_000_000
            }
        ]
    );
}

#[test]
fn thermal_critical_lifecycle_and_low_space_guarantee_container_finalization() {
    for (trigger, expected_reason) in [
        (ThermalStatus::Critical, VideoStopReason::ThermalCriticalFinalized),
        (ThermalStatus::None, VideoStopReason::StorageFullHardStop),
    ] {
        let (mut coord, port, clock, guard) = setup_coordinator(20 * 1_073_741_824);
        let _surface = coord
            .start(
                &default_profile(),
                StorageDestination::DefaultMediaStore,
                LowSpaceWarningThreshold::Gb5,
                0,
                AudioRecordingConfig::default(),
            )
            .expect("start");
        clock.advance(Duration::from_secs(1));

        if trigger == ThermalStatus::None {
            port.free_bytes.store(500 * 1024 * 1024, Ordering::SeqCst);
        }
        let action = coord.poll_tick(trigger);
        assert_eq!(action, CoordinatorAction::NeedFinalize(expected_reason.clone()));

        let phase = coord
            .finalize_after_render_detach(expected_reason.clone(), Duration::from_secs(5))
            .expect("finalize");
        match phase {
            CoordinatorPhase::SavedWithReason { saved, reason } => {
                assert_eq!(reason, &expected_reason);
                assert!(saved.media_uri.is_some());
            }
            other => panic!("expected SavedWithReason, got {other:?}"),
        }
        assert_eq!(port.finish_calls.load(Ordering::SeqCst), 1);
        assert!(guard.end_after_finish.load(Ordering::SeqCst));
    }
}

#[test]
fn lifecycle_interrupted_on_home_or_eviction_saves_and_keeps_guard_until_done() {
    let (mut coord, port, clock, guard) = setup_coordinator(20 * 1_073_741_824);
    let _surface = coord
        .start(
            &default_profile(),
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
        )
        .expect("start");
    clock.advance(Duration::from_secs(3));
    let phase = coord
        .finalize_after_render_detach(VideoStopReason::LifecycleInterrupted, Duration::from_secs(5))
        .expect("finalize");
    assert!(matches!(
        phase,
        CoordinatorPhase::SavedWithReason {
            reason: VideoStopReason::LifecycleInterrupted,
            ..
        }
    ));
    assert_eq!(port.finish_calls.load(Ordering::SeqCst), 1);
    assert!(guard.end_after_finish.load(Ordering::SeqCst));
}

#[test]
fn start_refuses_below_hard_stop_or_missing_codec_without_leaking_guard() {
    let (mut low_space_coord, _, _, guard_low) = setup_coordinator(512 * 1024 * 1024);
    let err = low_space_coord
        .start(
            &default_profile(),
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
        )
        .expect_err("must reject low space");
    assert_eq!(err, CoordinatorError::InsufficientStorageSpace);
    assert_eq!(
        low_space_coord.phase(),
        &CoordinatorPhase::Failed(VideoStopReason::StorageFullHardStop)
    );
    assert_eq!(low_space_coord.space_status(), SpaceStatus::BelowHardStop);
    assert!(!guard_low.active.load(Ordering::SeqCst));

    let (mut broken_coord, port, _, guard_broken) = setup_coordinator(20 * 1_073_741_824);
    port.fail_open.store(true, Ordering::SeqCst);
    let err = broken_coord
        .start(
            &default_profile(),
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
        )
        .expect_err("must report codec error");
    assert!(matches!(
        err,
        CoordinatorError::Encoder(VideoEncoderPortError::StartFailed { .. })
    ));
    assert!(matches!(
        broken_coord.phase(),
        CoordinatorPhase::Failed(VideoStopReason::EncoderOrMuxerError { .. })
    ));
    assert!(!guard_broken.active.load(Ordering::SeqCst));
    assert_eq!(guard_broken.begin_calls.load(Ordering::SeqCst), 1);
    assert_eq!(guard_broken.end_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn container_sink_va7_enforces_monotonic_pts_and_fragment_flushes() {
    let segment = SegmentPolicy::SplitBySizeBytes {
        max_bytes: SegmentMaxBytes::new_bytes(64 * 1024 * 1024).expect("valid segment"),
    };
    let mut sink = InMemoryContainerSink::new(ContainerFormat::FragmentedMp4, segment);
    assert_eq!(sink.container_format(), ContainerFormat::FragmentedMp4);
    assert_eq!(sink.segment_policy(), segment);

    let video_track = sink.add_track(ContainerTrackKind::Video).expect("video track");
    let audio_track = sink.add_track(ContainerTrackKind::Audio).expect("audio track");

    sink.write_sample(&EncodedPacket {
        track: video_track,
        pts_us: 0,
        is_keyframe: true,
        payload: vec![1, 2, 3, 4],
    })
    .expect("first packet");
    sink.write_sample(&EncodedPacket {
        track: audio_track,
        pts_us: 0,
        is_keyframe: true,
        payload: vec![5, 6],
    })
    .expect("first audio");
    assert_eq!(sink.flush_fragment().expect("flush"), 1);
    assert_eq!(sink.fragments_flushed(), 1);

    let non_monotonic = sink.write_sample(&EncodedPacket {
        track: video_track,
        pts_us: 0,
        is_keyframe: false,
        payload: vec![7],
    });
    assert!(matches!(non_monotonic, Err(ContainerSinkError::NonMonotonicPts { .. })));

    let total_bytes = sink.finalize().expect("finalize");
    assert_eq!(total_bytes, 6);
    assert!(sink.is_finalized());
    assert_eq!(sink.packets_written(), 2);
}
