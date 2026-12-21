//! Тесты заглушек: что получает приложение, какие события приходят в очередь, что остаётся в журнале.

use std::num::{NonZeroU32, NonZeroUsize};
use std::time::Duration;

use shell_contract::audio_capture::{AudioCaptureError, AudioCaptureService, AudioCaptureSpec};
use shell_contract::clock::MonotonicNanos;
use shell_contract::commands::{
    CommandOutcome, FrameRate, FrameRateOutcome, PlatformCommand, ScreenWake, ShellCommands,
};
use shell_contract::diagnostics::ShellDiagnostics;
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::{ShellEventReceiver, ShellEventSender, ShellQueueConfig, shell_event_channel};
use shell_contract::haptics::{HapticOutcome, HapticPattern, HapticRecordingMode, HapticsService};
use shell_contract::motion::{GyroRequest, MotionSource, SensorRate};
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptKind, OperatorPromptService};
use shell_contract::performance_hint::{HintThreadId, PerformanceHintError, PerformanceHintService};
use shell_contract::permission::{AudioPermission, CameraPermission};
use shell_contract::power::{BatterySampleSource, BatteryStateError, BatteryStateSource, CurrentNowUnit, PowerSource};
use shell_contract::power::{PowerSamplingPeriod, PowerSamplingRequest};
use shell_contract::raw_sensor::{RawSensorKind, RawSensorRequest, RawSensorStartError, SceneSensorSource};
use shell_contract::still_media::{
    EncodeError, HeifEncodeSettings, HeifEncoderService, JpegCompressor, MediaStoreService, PendingMediaRequest,
    ShutterSoundService,
};
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError};
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoOutputTarget, VideoRecorderFailure, VideoRecorderService, VideoRecorderSpec,
};

use super::commands::{DesktopShellCommands, FRAME_RATE_UNSUPPORTED_STATUS, PermissionPolicy, PermissionPolicyHandle};
use super::diagnostics::DesktopDiagnostics;
use super::haptics::DesktopHaptics;
use super::media_store::DesktopMediaStore;
use super::operator_prompt::DesktopOperatorPrompts;
use super::performance_hint::DesktopPerformanceHints;
use super::refusal::{CommandRefusals, PlatformFailureCounter};
use super::sensors::{DesktopMotion, DesktopSceneSensors};
use super::sound::DesktopShutterSound;
use super::still_encoders::{
    DesktopHeifEncoder, DesktopJpegCompressor, HEIF_UNAVAILABLE_REASON, JPEG_UNAVAILABLE_REASON,
};
use super::thermal_power::{DesktopPowerSources, DesktopThermal};
use super::video_recorder::{DesktopAudioCapture, DesktopVideoRecorder, VIDEO_UNAVAILABLE_REASON};
use crate::event_link::EventLink;
use crate::run_journal::{JOURNAL_FILE_NAME, RunJournal, StubService};
use crate::test_support::{ManualClock, TempDir, read_json_lines};

struct Rig {
    dir: TempDir,
    journal: RunJournal,
    sender: ShellEventSender,
    receiver: ShellEventReceiver,
    failures: PlatformFailureCounter,
    refusals: CommandRefusals,
}

fn rig_with_queue(config: ShellQueueConfig) -> Rig {
    let dir = TempDir::new("stubs");
    let journal = RunJournal::open(dir.path(), ManualClock::starting_at(7)).expect("журнал");
    let (sender, receiver) = shell_event_channel(config).expect("очередь");
    let failures = PlatformFailureCounter::new();
    let refusals = CommandRefusals::new(journal.clone(), EventLink::new(sender.clone()), failures.clone());
    Rig {
        dir,
        journal,
        sender,
        receiver,
        failures,
        refusals,
    }
}

fn rig() -> Rig {
    rig_with_queue(ShellQueueConfig::default())
}

impl Rig {
    /// Все события, ожидающие в очереди.
    fn drain_events(&self) -> Vec<ShellEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.receiver.try_recv() {
            events.push(event);
        }
        events
    }

    fn journal_lines(&self) -> Vec<serde_json::Value> {
        read_json_lines(&self.dir.path().join(JOURNAL_FILE_NAME))
    }
}

fn expect_failure_event(events: &[ShellEvent], command: PlatformCommand) {
    let matching = events.iter().filter(|event| {
        matches!(event, ShellEvent::PlatformCommandFailed(failure) if failure.command == command && !failure.reason.is_empty())
    });
    assert_eq!(
        matching.count(),
        1,
        "ровно один отказ команды {command:?}, события: {events:?}"
    );
}

#[test]
fn camera_permission_follows_policy_and_policy_can_change_live() {
    let rig = rig();
    let policy = PermissionPolicyHandle::new(PermissionPolicy::Granted);
    let commands = DesktopShellCommands::new(rig.refusals.clone(), policy.clone());

    assert_eq!(commands.request_camera_permission(), CommandOutcome::Queued);
    policy.set(PermissionPolicy::Denied);
    assert_eq!(commands.request_camera_permission(), CommandOutcome::Queued);

    let events = rig.drain_events();
    assert!(matches!(
        events[0],
        ShellEvent::CameraPermission(CameraPermission::Granted)
    ));
    assert!(matches!(
        events[1],
        ShellEvent::CameraPermission(CameraPermission::Denied)
    ));
    assert_eq!(events.len(), 2);
    let outcomes: Vec<_> = rig.journal_lines().iter().map(|line| line["outcome"].clone()).collect();
    assert_eq!(outcomes, vec!["granted", "denied"]);
}

#[test]
fn camera_permission_answer_that_cannot_be_delivered_is_reported_not_swallowed() {
    let rig = rig();
    let commands = DesktopShellCommands::new(
        rig.refusals.clone(),
        PermissionPolicyHandle::new(PermissionPolicy::Granted),
    );
    let Rig {
        receiver,
        journal,
        refusals,
        dir,
        ..
    } = rig;
    drop(receiver);

    // Приёмника событий больше нет: исполнять некому.
    assert_eq!(commands.request_camera_permission(), CommandOutcome::NotAttached);

    let lines = read_json_lines(&dir.path().join(JOURNAL_FILE_NAME));
    assert_eq!(lines[0]["outcome"], "failed", "в журнале сбой, а не «выдано»");
    assert_eq!(journal.count(StubService::Permissions), 1);
    drop(refusals);
}

#[test]
fn full_event_queue_turns_into_backpressure() {
    let rig = rig_with_queue(ShellQueueConfig {
        touch_capacity: 1,
        critical_capacity: 1,
    });
    let commands = DesktopShellCommands::new(
        rig.refusals.clone(),
        PermissionPolicyHandle::new(PermissionPolicy::Granted),
    );

    // Общая ёмкость канала = касания + запас критичных = 2: два ответа помещаются, третий — нет.
    assert_eq!(commands.request_camera_permission(), CommandOutcome::Queued);
    assert_eq!(commands.request_camera_permission(), CommandOutcome::Queued);
    assert_eq!(commands.request_camera_permission(), CommandOutcome::Backpressure);
    assert_eq!(rig.sender.stats().critical_events_lost, 1);
}

#[test]
fn gallery_is_queued_then_refused_with_reason_event() {
    let rig = rig();
    let commands = DesktopShellCommands::new(
        rig.refusals.clone(),
        PermissionPolicyHandle::new(PermissionPolicy::Granted),
    );

    assert_eq!(commands.open_system_gallery(), CommandOutcome::Queued);

    expect_failure_event(&rig.drain_events(), PlatformCommand::OpenSystemGallery);
    assert_eq!(rig.journal.count(StubService::Gallery), 1);
    assert_eq!(rig.failures.count(), 1);
    assert_eq!(rig.journal_lines()[0]["outcome"], "unsupported");
}

#[test]
fn frame_rate_is_rejected_with_named_status_and_keeps_queue_untouched() {
    let rig = rig();
    let commands = DesktopShellCommands::new(
        rig.refusals.clone(),
        PermissionPolicyHandle::new(PermissionPolicy::Granted),
    );

    let outcome = commands.set_preferred_frame_rate(FrameRate::new(120.0).expect("частота"));

    assert_eq!(
        outcome,
        FrameRateOutcome::Rejected {
            status: FRAME_RATE_UNSUPPORTED_STATUS
        }
    );
    assert!(rig.drain_events().is_empty(), "частота не шлёт событий");
    assert_eq!(rig.journal_lines()[0]["detail"], "120 Гц");
}

#[test]
fn keep_screen_on_is_journaled_with_direction_and_refused() {
    let rig = rig();
    let commands = DesktopShellCommands::new(
        rig.refusals.clone(),
        PermissionPolicyHandle::new(PermissionPolicy::Granted),
    );

    assert_eq!(commands.keep_screen_on(ScreenWake::KeepOn), CommandOutcome::Queued);
    assert_eq!(commands.keep_screen_on(ScreenWake::AllowSleep), CommandOutcome::Queued);

    let events = rig.drain_events();
    assert_eq!(events.len(), 2);
    let details: Vec<_> = rig.journal_lines().iter().map(|line| line["detail"].clone()).collect();
    assert_eq!(details, vec!["keep_on", "allow_sleep"]);
    assert_eq!(rig.failures.count(), 2);
}

#[test]
fn haptics_say_unsupported_for_every_pattern_and_remember_the_mode() {
    let rig = rig();
    let haptics = DesktopHaptics::new(rig.journal.clone());

    for pattern in HapticPattern::ALL {
        assert_eq!(haptics.play(pattern), HapticOutcome::Unsupported);
    }
    assert_eq!(haptics.recording_mode(), HapticRecordingMode::Normal);
    haptics.set_recording_mode(HapticRecordingMode::RecordingActive);
    assert_eq!(haptics.recording_mode(), HapticRecordingMode::RecordingActive);

    // 9 паттернов + смена режима: методы по умолчанию не прошли мимо журнала.
    assert_eq!(rig.journal.count(StubService::Haptics), 10);
    assert!(rig.drain_events().is_empty());
}

#[test]
fn shutter_and_video_sounds_are_each_refused_with_their_own_command() {
    let rig = rig();
    let sound = DesktopShutterSound::new(rig.refusals.clone());

    assert_eq!(sound.play_shutter_sound(), CommandOutcome::Queued);
    assert_eq!(sound.play_video_start_sound(), CommandOutcome::Queued);
    assert_eq!(sound.play_video_stop_sound(), CommandOutcome::Queued);

    let events = rig.drain_events();
    expect_failure_event(&events, PlatformCommand::PlayShutterSound);
    expect_failure_event(&events, PlatformCommand::PlayVideoStartSound);
    expect_failure_event(&events, PlatformCommand::PlayVideoStopSound);
    assert_eq!(rig.journal.count(StubService::ShutterSound), 3);
}

#[test]
fn performance_hints_are_unsupported_with_reason() {
    let rig = rig();
    let hints = DesktopPerformanceHints::new(rig.journal.clone());

    assert!(
        matches!(hints.current_thread(), Err(PerformanceHintError::Unsupported { reason }) if reason.contains("ПК"))
    );
    let session = hints.create_session(&[HintThreadId::from_raw(5)], Duration::from_millis(8));
    assert!(matches!(session.err(), Some(PerformanceHintError::Unsupported { .. })));
    assert_eq!(rig.journal.count(StubService::PerformanceHints), 2);
}

#[test]
fn operator_prompt_text_reaches_the_journal() {
    let rig = rig();
    let prompts = DesktopOperatorPrompts::new(rig.journal.clone());

    let prompt = OperatorPrompt::new(OperatorPromptKind::Act, "ЩЁЛКНИ ЛАМПОЙ", "шаг 1");
    assert_eq!(prompts.show(&prompt), CommandOutcome::Queued);
    assert_eq!(prompts.clear(), CommandOutcome::Queued);

    let lines = rig.journal_lines();
    assert_eq!(lines[0]["detail"], "[act] ЩЁЛКНИ ЛАМПОЙ — шаг 1");
    assert_eq!(lines[1]["call"], "clear");
}

#[test]
fn still_encoders_fail_with_reason_and_record() {
    let rig = rig();
    let photos = TempDir::new("encoders-photos");
    let store = DesktopMediaStore::new(photos.path().to_owned(), rig.journal.clone());
    let pending = store
        .create_pending(&PendingMediaRequest {
            display_name: "IMG.HEIC".to_owned(),
            mime_type: "image/heic".to_owned(),
            relative_path: String::new(),
            date_taken_millis: 0,
        })
        .expect("черновик");
    let settings = HeifEncodeSettings {
        width: 4000,
        height: 3000,
        rotation_degrees: 0,
        quality: 90,
        exif_tiff: None,
    };

    let heif = DesktopHeifEncoder::new(rig.journal.clone());
    let jpeg = DesktopJpegCompressor::new(rig.journal.clone());

    assert!(
        matches!(heif.open(pending.as_ref(), &settings).err(), Some(EncodeError::Platform(reason)) if reason == HEIF_UNAVAILABLE_REASON)
    );
    assert!(
        matches!(jpeg.compress(&[0; 16], 2, 2, 90), Err(EncodeError::Platform(reason)) if reason == JPEG_UNAVAILABLE_REASON)
    );
    assert_eq!(rig.journal.count(StubService::HeifEncoder), 1);
    assert_eq!(rig.journal.count(StubService::JpegCompressor), 1);
}

#[test]
fn video_recorder_says_unavailable_instead_of_staying_silent() {
    let rig = rig();
    let recorder = DesktopVideoRecorder::new(rig.refusals.clone());
    let spec = VideoRecorderSpec {
        target: VideoOutputTarget::FilePath {
            path: "/x.mp4".to_owned(),
        },
        width: 3840,
        height: 2160,
        fps: 60,
        bitrate_bps: 1,
        i_frame_interval_s: 1,
        orientation_hint_degrees: 0,
        codec: shell_contract::video_recorder::VideoCodecKind::Hevc,
        color: shell_contract::video_recorder::VideoRecorderColor::default(),
        audio: shell_contract::video_recorder::VideoAudioTrackSpec::Disabled,
        packet_journal: Default::default(),
        packet_journal_backend: Default::default(),
    };

    let opened = recorder.open(&spec);
    assert!(
        matches!(opened.err(), Some(VideoRecorderFailure::EncoderStartFailed { reason }) if reason == VIDEO_UNAVAILABLE_REASON)
    );
    assert!(matches!(
        recorder.available_space_bytes(&spec.target),
        Err(VideoRecorderFailure::Platform { .. })
    ));
    assert!(!recorder.has_audio_permission());
    assert_eq!(recorder.request_audio_permission(), CommandOutcome::Queued);
    assert_eq!(
        recorder.start_foreground_service(ForegroundMicUsage::CameraOnly),
        CommandOutcome::Queued
    );
    assert_eq!(recorder.stop_foreground_service(), CommandOutcome::Queued);

    let events = rig.drain_events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ShellEvent::AudioPermission(AudioPermission::Denied)))
    );
    expect_failure_event(&events, PlatformCommand::StartVideoForegroundService);
    expect_failure_event(&events, PlatformCommand::StopVideoForegroundService);
    assert_eq!(rig.journal.count(StubService::VideoRecorder), 4);
    assert!(
        rig.journal_lines()
            .iter()
            .any(|line| line["call"] == "open" && line["detail"] == "3840x2160 @ 60 кадров/с")
    );
}

#[test]
fn audio_capture_refuses_to_open_a_stream() {
    let rig = rig();
    let audio = DesktopAudioCapture::new(rig.journal.clone());

    assert!(matches!(
        audio.open_stream(&AudioCaptureSpec::default()).err(),
        Some(AudioCaptureError::OpenFailed { .. })
    ));
    assert_eq!(audio.query_coexistence(), Default::default());
    assert_eq!(rig.journal.count(StubService::AudioCapture), 2);
}

#[test]
fn motion_subscriptions_are_alive_but_carry_no_data() {
    let rig = rig();
    let motion = DesktopMotion::new(rig.journal.clone());
    let request = GyroRequest {
        rate: SensorRate::new(NonZeroU32::new(200).expect("частота")),
        retained: Duration::from_secs(2),
    };

    let gyro = motion.start_gyro(request).expect("подписка");
    let orientation = motion.start_orientation().expect("подписка");
    let gravity = motion.start_gravity().expect("подписка");

    assert_eq!(gyro.ring().stats().stored, 0, "гироскоп не отдаёт данных");
    assert_eq!(orientation.accelerometer_samples(), 0);
    assert_eq!(
        gravity.slot().read(),
        shell_contract::gravity::GravityReading::NoSampleYet
    );
    assert_eq!(rig.journal.count(StubService::Motion), 3);
}

#[test]
fn scene_sensors_list_is_empty_and_any_sensor_is_absent() {
    let rig = rig();
    let sensors = DesktopSceneSensors::new(rig.journal.clone());

    assert!(sensors.scene_sensor_requests().is_empty());
    let request = RawSensorRequest::on_change(RawSensorKind::Accelerometer, NonZeroUsize::new(4).expect("ёмкость"));
    assert!(matches!(
        sensors.start_raw_sensor(request).err(),
        Some(RawSensorStartError::SensorAbsent { sensor }) if sensor == "accelerometer"
    ));
    assert_eq!(rig.journal.count(StubService::SceneSensors), 2);
}

#[test]
fn thermal_and_power_report_not_connected() {
    let rig = rig();
    let thermal = DesktopThermal::new(rig.journal.clone());
    let power = DesktopPowerSources::new(rig.journal.clone());

    assert!(matches!(
        thermal.current_status(),
        Err(ThermalSourceError::Unavailable(_))
    ));
    assert_eq!(thermal.headroom(HeadroomForecast::NOW), ThermalHeadroom::Unavailable);
    let request = PowerSamplingRequest {
        period: PowerSamplingPeriod::new(Duration::from_secs(1)).expect("период"),
        ring_capacity: NonZeroUsize::new(8).expect("ёмкость"),
        current_now_unit: CurrentNowUnit::Microamps,
    };
    assert!(power.start_sampling(request).is_err());
    assert_eq!(power.battery_state_now().err(), Some(BatteryStateError::NotAttached));
    assert_eq!(
        power.battery_sample_now(CurrentNowUnit::Milliamps).err(),
        Some(BatteryStateError::NotAttached)
    );

    assert_eq!(rig.journal.count(StubService::Thermal), 2);
    assert_eq!(rig.journal.count(StubService::Power), 1);
    assert_eq!(rig.journal.count(StubService::Battery), 2);
}

#[test]
fn diagnostics_count_real_refusals_and_queue_drops_and_do_not_touch_the_journal() {
    let rig = rig_with_queue(ShellQueueConfig {
        touch_capacity: 1,
        critical_capacity: 4,
    });
    let commands = DesktopShellCommands::new(
        rig.refusals.clone(),
        PermissionPolicyHandle::new(PermissionPolicy::Granted),
    );
    let diagnostics = DesktopDiagnostics::new(EventLink::new(rig.sender.clone()), rig.failures.clone());
    assert_eq!(diagnostics.counters().platform_command_failures, 0);

    commands.open_system_gallery();
    let touch = |index: i64| {
        ShellEvent::Touch(TouchSample {
            pointer: PointerId::new(0),
            phase: TouchPhase::Moved,
            position: SurfacePoint { x_px: 1.0, y_px: 1.0 },
            time: MonotonicNanos::from_nanos(index),
        })
    };
    rig.sender.send(touch(1));
    rig.sender.send(touch(2));

    let counters = diagnostics.counters();
    assert_eq!(counters.platform_command_failures, 1);
    assert_eq!(counters.touch_samples_dropped, 1, "второе касание не поместилось");
    assert_eq!(counters.live_global_refs, 0);
    assert_eq!(rig.journal.snapshot().total(), 1, "опрос счётчиков не пишет в журнал");
}
