//! Модульные и сценарийные тесты координатора видеозаписи на ПК с fake-портами.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в интеграционных тестах паника допустима"
)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::surface::{NativeSurface, PlatformWindow, SurfaceGeneration};
use shell_contract::thermal::ThermalStatus;
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::time_source::{SharedTimeSource, TimeReadError, TimeSource};
use video_contract::{
    AudioRecordingConfig, BitratePreset, ContainerFormat, LowSpaceWarningThreshold, SegmentMaxBytes, SegmentPolicy,
    SpaceStatus, StorageDestination, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest,
    VideoResolution, VideoStopReason, resolve_video_profile,
};
use video_output::ports::{
    ActiveVideoEncoder, AudioGuardMode, ContainerSinkError, ContainerTrackKind, EncodedPacket, EncoderFinishStats,
    EncoderHealth, EncoderPauseState, InMemoryContainerSink, LifecycleGuardPort, StoragePortError, VideoContainerSink,
    VideoEncoderPort, VideoEncoderPortError, VideoSessionOpenRequest,
};
use video_output::{
    CoordinatorAction, CoordinatorError, CoordinatorPhase, PauseTimeline, RenderPauseDirective, TimestampMapping,
    VideoRecordingCoordinator,
};

/// Ручные часы с началом записи в `start_ns` по шкале `BOOTTIME`.
fn manual_time(start_ns: i64) -> Arc<ManualTimeSource> {
    ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(start_ns))
}

fn now(time: &ManualTimeSource) -> BoottimeNanos {
    time.boottime().expect("ручные часы читаются всегда")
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
    /// Сколько раз координатор спросил свободное место.
    space_probes: AtomicU64,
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
            space_probes: AtomicU64::new(0),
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
            video_pts_forced_steps: 0,
        })
    }

    fn abort(self: Box<Self>) {
        self.port.abort_calls.fetch_add(1, Ordering::SeqCst);
    }
}

impl VideoEncoderPort for FakeEncoderPort {
    fn available_space_bytes(&self, _destination: &StorageDestination) -> Result<u64, StoragePortError> {
        self.space_probes.fetch_add(1, Ordering::SeqCst);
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
                space_probes: AtomicU64::new(0),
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
    Arc<ManualTimeSource>,
    Arc<FakeGuardState>,
) {
    let guard_state = Arc::new(FakeGuardState::default());
    let encoder_port = Arc::new(FakeEncoderPort::new(free_bytes, Arc::clone(&guard_state)));
    let clock = manual_time(1_000_000_000);
    let guard = Arc::new(FakeLifecycleGuard {
        state: Arc::clone(&guard_state),
    });
    let coordinator = VideoRecordingCoordinator::new(
        Arc::new(SharedFakeEncoderPort(Arc::clone(&encoder_port))),
        Arc::clone(&clock) as SharedTimeSource,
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
    timeline.start(now(&clock));
    let mut emitted_pts = Vec::new();

    // 1.5 s активной записи.
    for step in 1..=3 {
        clock.advance(Duration::from_millis(500));
        if let TimestampMapping::Adjusted(ts) = timeline.map_video_timestamp_ns(now(&clock)) {
            emitted_pts.push(ts.as_nanos());
        } else {
            panic!("frame {step} must be emitted");
        }
    }

    // Пауза на 2 секунды.
    let pause_outcome = coord.pause().expect("pause succeeds");
    assert_eq!(pause_outcome.render, RenderPauseDirective::Pause);
    timeline.pause(now(&clock)).expect("timeline pause");
    assert_eq!(coord.phase(), &CoordinatorPhase::Paused);

    clock.advance(Duration::from_secs(2));
    assert_eq!(
        timeline.map_video_timestamp_ns(now(&clock)),
        TimestampMapping::PausedDrop
    );

    // Возобновление и ещё 1.0 s активной записи.
    let resume_outcome = coord.resume().expect("resume succeeds");
    let offset_ns = timeline.resume(now(&clock)).expect("timeline resume");
    assert_eq!(
        resume_outcome.render,
        RenderPauseDirective::Resume {
            paused_offset_ns: offset_ns
        }
    );
    assert_eq!(offset_ns, 2_000_000_000);

    clock.advance(Duration::from_millis(500));
    let after_resume_1 = match timeline.map_video_timestamp_ns(now(&clock)) {
        TimestampMapping::Adjusted(ts) => ts.as_nanos(),
        other => panic!("unexpected mapping after resume: {other:?}"),
    };
    clock.advance(Duration::from_millis(500));
    let after_resume_2 = match timeline.map_video_timestamp_ns(now(&clock)) {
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

    let ckpt = sink.flush_checkpoint().expect("checkpoint");
    assert_eq!(ckpt.fragments_flushed, 2);
    assert_eq!(ckpt.bytes_written, 6);
    assert!(!ckpt.segment_limit_reached);

    let total_bytes = sink.finalize().expect("finalize");
    assert_eq!(total_bytes, 6);
    assert!(sink.is_finalized());
    assert_eq!(sink.packets_written(), 2);
}

#[test]
fn usb_otg_unavailable_rejects_start_before_opening_encoder_or_guard() {
    let (mut coord, port, _, guard) = setup_coordinator(20 * 1_073_741_824);
    port.usb_disconnected.store(true, Ordering::SeqCst);
    let uri = video_contract::UriRef::try_from(
        "content://com.android.externalstorage.documents/tree/4E21-0000%3A".to_owned(),
    )
    .expect("uri");
    let err = coord
        .start(
            &default_profile(),
            StorageDestination::UsbOtgSaf(uri),
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
        )
        .expect_err("отсутствующий USB OTG обязан блокировать старт");
    assert!(matches!(
        err,
        CoordinatorError::Storage(StoragePortError::UsbDisconnected)
    ));
    assert_eq!(
        coord.phase(),
        &CoordinatorPhase::Failed(VideoStopReason::UsbOtgDisconnected)
    );
    // Кодер и ForegroundService вообще не запускались.
    assert_eq!(guard.begin_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port.finish_calls.load(Ordering::SeqCst), 0);
    assert_eq!(port.abort_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn recording_space_budget_and_a1_reserve_calculation_for_aac_and_wav_24bit() {
    use video_contract::{AacBitrateKbps, AudioChannelLayout, AudioDspSettings, AudioFormat, PcmBitDepth};
    use video_output::{RecordingSpaceBudget, audio_bitrate_bps_for};

    // 1) HEVC 60 Мбит/с + AAC 256 кбит/с, свободно 11 ГиБ: резерв 1 ГиБ, доступно 10 ГиБ.
    let aac_cfg = AudioRecordingConfig {
        format: AudioFormat::Aac {
            bitrate_kbps: AacBitrateKbps::Kbps256,
        },
        ..AudioRecordingConfig::default()
    };
    let aac_bps = audio_bitrate_bps_for(true, &aac_cfg);
    assert_eq!(aac_bps, 256_000);
    let mut budget_aac =
        RecordingSpaceBudget::new(11 * 1_073_741_824, 60_000_000, aac_bps, LowSpaceWarningThreshold::Gb5);
    let est_aac = budget_aac.current_estimate();
    assert_eq!(est_aac.reserve_bytes, 1_073_741_824);
    assert_eq!(est_aac.total_bitrate_bps, 60_256_000);
    // 10 ГиБ * 8 / 60_256_000 ≈ 1425 секунд.
    let expected_aac_secs = (10_u128 * 1_073_741_824 * 8 / 60_256_000) as u64;
    assert_eq!(est_aac.remaining_seconds, expected_aac_secs);
    assert_eq!(est_aac.status, SpaceStatus::Ok);

    // 2) HEVC 60 Мбит/с + WAV LPCM 24-bit stereo (48_000 * 2 * 24 = 2_304_000 бит/с).
    let wav_cfg = AudioRecordingConfig {
        dsp: AudioDspSettings {
            channels: AudioChannelLayout::Stereo,
            ..AudioDspSettings::default()
        },
        format: AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24,
        },
        ..AudioRecordingConfig::default()
    };
    let wav_bps = audio_bitrate_bps_for(true, &wav_cfg);
    assert_eq!(wav_bps, 2_304_000);
    let budget_wav = RecordingSpaceBudget::new(11 * 1_073_741_824, 60_000_000, wav_bps, LowSpaceWarningThreshold::Gb5);
    let est_wav = budget_wav.current_estimate();
    assert_eq!(est_wav.total_bitrate_bps, 62_304_000);
    let expected_wav_secs = (10_u128 * 1_073_741_824 * 8 / 62_304_000) as u64;
    assert_eq!(est_wav.remaining_seconds, expected_wav_secs);
    assert!(est_wav.remaining_seconds < est_aac.remaining_seconds);

    // 3) Сверхвысокий битрейт (1.2 Гбит/с): резерв A1 поднимается до 10 с = 1.5 ГБ (> 1 ГиБ).
    let high_budget = RecordingSpaceBudget::new(2 * 1_000_000_000, 1_200_000_000, 0, LowSpaceWarningThreshold::Gb2);
    assert_eq!(high_budget.reserve_bytes(), 1_500_000_000);
    let est_high = high_budget.estimate_for_free(1_500_000_000);
    assert_eq!(est_high.status, SpaceStatus::BelowHardStop);
    assert_eq!(est_high.remaining_seconds, 0);

    // Прирост записанных байт между опросами ОС честно уменьшает remaining_seconds.
    let updated = budget_aac.update_from_written_delta(60_256_000 / 8 * 10);
    assert!(updated.remaining_seconds < est_aac.remaining_seconds);
}

#[test]
fn seekable_fd_writer_classifies_usb_disconnect_and_tracks_written_bytes() {
    use std::io::{self, Cursor, Seek, SeekFrom, Write};
    use video_output::{SeekableFdWriter, StorageIoFailureKind};

    struct FailingUsbWriter {
        bytes_until_eio: usize,
        written: usize,
    }

    impl Write for FailingUsbWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.written >= self.bytes_until_eio {
                return Err(io::Error::from_raw_os_error(19)); // ENODEV
            }
            let room = self.bytes_until_eio - self.written;
            let take = buf.len().min(room);
            self.written += take;
            Ok(take)
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.written >= self.bytes_until_eio {
                return Err(io::Error::from_raw_os_error(5)); // EIO
            }
            Ok(())
        }
    }

    impl Seek for FailingUsbWriter {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            match pos {
                SeekFrom::Start(p) => Ok(p),
                _ => Ok(self.written as u64),
            }
        }
    }

    // Нормальная запись + seek назад не завышают high-water счётчик.
    let mut ok_writer = SeekableFdWriter::with_capacity(64, Cursor::new(Vec::<u8>::new()));
    ok_writer.write_all(&[1_u8; 100]).expect("write");
    assert_eq!(ok_writer.bytes_written(), 100);
    ok_writer.seek(SeekFrom::Start(8)).expect("seek back");
    ok_writer.write_all(&[2_u8; 8]).expect("patch header");
    assert_eq!(ok_writer.bytes_written(), 100);
    assert_eq!(ok_writer.last_io_failure(), None);

    // Обрыв USB (ENODEV / EIO) классифицируется без паники и зависаний.
    let mut failing = SeekableFdWriter::with_capacity(
        16,
        FailingUsbWriter {
            bytes_until_eio: 32,
            written: 0,
        },
    );
    let write_res = failing.write_all(&[9_u8; 128]).and_then(|()| failing.flush());
    assert!(write_res.is_err());
    assert_eq!(failing.last_io_failure(), Some(StorageIoFailureKind::Disconnected));
}

/// Темп опроса свободного места и длительность записи идут по часам координатора, а не по настоящим.
#[test]
fn space_poll_and_duration_follow_the_coordinator_clock() {
    let (mut coord, port, clock, _guard) = setup_coordinator(20 * 1_073_741_824);
    coord
        .start(
            &default_profile(),
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
        )
        .expect("start");
    let probes_after_start = port.space_probes.load(Ordering::SeqCst);
    let probes = || port.space_probes.load(Ordering::SeqCst) - probes_after_start;

    // Настоящего времени прошло больше периода опроса, а по часам — ноль.
    std::thread::sleep(Duration::from_millis(1_100));
    assert_eq!(coord.poll_tick(ThermalStatus::None), CoordinatorAction::Continue);
    assert_eq!(probes(), 0);
    assert_eq!(coord.telemetry().recorded_duration_us, 0);

    clock.advance(Duration::from_secs(1) - Duration::from_nanos(1));
    coord.poll_tick(ThermalStatus::None);
    assert_eq!(probes(), 0, "за наносекунду до срока опроса нет");

    clock.advance(Duration::from_nanos(1));
    coord.poll_tick(ThermalStatus::None);
    assert_eq!(probes(), 1);
    assert_eq!(coord.telemetry().recorded_duration_us, 1_000_000);
}

/// Часы, у которых шкалы не читаются (ветка отказа `clock_gettime`).
#[derive(Debug)]
struct UnreadableTime;

impl TimeSource for UnreadableTime {
    fn instant(&self) -> std::time::Instant {
        std::time::Instant::now()
    }

    fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError> {
        Err(TimeReadError {
            clock: "CLOCK_MONOTONIC",
            errno: 22,
        })
    }

    fn boottime(&self) -> Result<BoottimeNanos, TimeReadError> {
        Err(TimeReadError {
            clock: "CLOCK_BOOTTIME",
            errno: 22,
        })
    }

    fn real_wait(&self, remaining: Duration) -> Duration {
        remaining
    }
}

/// Отказ часов не роняет запись: время считается нулевым, как и раньше.
#[test]
fn unreadable_clock_keeps_the_recording_alive_with_zero_time() {
    let guard_state = Arc::new(FakeGuardState::default());
    let port = Arc::new(FakeEncoderPort::new(20 * 1_073_741_824, Arc::clone(&guard_state)));
    let mut coord = VideoRecordingCoordinator::new(
        Arc::new(SharedFakeEncoderPort(port)),
        Arc::new(UnreadableTime),
        Arc::new(FakeLifecycleGuard { state: guard_state }),
    );
    coord
        .start(
            &default_profile(),
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
        )
        .expect("start");

    assert_eq!(coord.poll_tick(ThermalStatus::None), CoordinatorAction::Continue);
    coord.pause().expect("pause");
    coord.resume().expect("resume");
    assert_eq!(coord.phase(), &CoordinatorPhase::Recording);
    assert_eq!(coord.telemetry().recorded_duration_us, 0);
}
