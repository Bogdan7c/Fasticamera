//! Тесты заглушек: что получает приложение, какие события приходят в очередь, что остаётся в журнале.

use std::num::{NonZeroU32, NonZeroUsize};
use std::time::{Duration, Instant};

use camera_source::NoticeBoard;

use shell_contract::audio_capture::{AudioCaptureService, AudioCaptureSpec};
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
use shell_contract::permission::CameraPermission;
use shell_contract::power::{BatterySampleSource, BatteryStateError, BatteryStateSource, CurrentNowUnit, PowerSource};
use shell_contract::power::{PowerSamplingPeriod, PowerSamplingRequest};
use shell_contract::raw_sensor::{RawSensorKind, RawSensorRequest, RawSensorStartError, SceneSensorSource};
use shell_contract::still_media::ShutterSoundService;
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError};
use shell_contract::time_source::SystemTimeSource;
use shell_contract::touch::{PointerId, SurfacePoint, TouchPhase, TouchSample};

use super::commands::{DesktopShellCommands, FRAME_RATE_UNSUPPORTED_STATUS, PermissionPolicy, PermissionPolicyHandle};
use super::diagnostics::DesktopDiagnostics;
use super::haptics::DesktopHaptics;
use super::operator_prompt::DesktopOperatorPrompts;
use super::performance_hint::DesktopPerformanceHints;
use super::refusal::{CommandRefusals, PlatformFailureCounter};
use super::sensors::{DesktopMotion, DesktopSceneSensors};
use super::silent_audio::{SILENCE_NOTICE_KEY, SilentAudioCapture};
use super::sound::DesktopShutterSound;
use super::thermal_power::{DesktopPowerSources, DesktopThermal};
use crate::event_link::EventLink;
use crate::run_journal::{JOURNAL_FILE_NAME, RunJournal, StubService};
use crate::test_support::{TempDir, manual_time, read_json_lines};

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
    let journal = RunJournal::open(dir.path(), manual_time(7)).expect("журнал");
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
fn a_source_without_sound_gives_paced_silence_and_says_so() {
    let rig = rig();
    let notices = NoticeBoard::default();
    let audio = SilentAudioCapture::new(rig.journal.clone(), notices.clone(), SystemTimeSource::shared());
    let spec = AudioCaptureSpec::default();

    let started = Instant::now();
    let mut stream = audio.open_stream(&spec).expect("поток тишины");
    let mut bytes = vec![0xFF; 7];
    let first = stream.read_chunk(&mut bytes).expect("первый блок");
    let second = stream.read_chunk(&mut bytes).expect("второй блок");

    // Два блока по 20 мс нельзя получить раньше, чем они «записаны».
    assert!(
        started.elapsed() >= Duration::from_millis(40),
        "{:?}",
        started.elapsed()
    );
    let frames = spec.sample_rate_hz / 50;
    assert_eq!(first.frames_read, frames);
    let expected = frames as usize * usize::from(spec.channel_count) * stream.encoding().bytes_per_sample();
    assert_eq!((first.bytes_read, bytes.len()), (expected, expected));
    assert!(bytes.iter().all(|&byte| byte == 0), "тишина");
    assert_eq!(second.timestamp_boottime_ns - first.timestamp_boottime_ns, 20_000_000);
    assert!(
        notices
            .snapshot()
            .iter()
            .any(|notice| notice.key.as_str() == SILENCE_NOTICE_KEY)
    );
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

/// Тишина идёт по часам приложения: на стоящих часах блок не появляется (чтение отдаёт пустой ответ и не висит), за
/// 1 нс до конца блока его нет, в срок — есть, и метка стоит по часам приложения.
#[test]
fn silence_waits_for_the_application_clock_and_never_hangs_on_a_standing_one() {
    let rig = rig();
    let time = manual_time(5_000_000_000);
    let audio = SilentAudioCapture::new(rig.journal.clone(), NoticeBoard::default(), time.clone());
    let mut stream = audio.open_stream(&AudioCaptureSpec::default()).expect("поток тишины");
    let mut bytes = Vec::new();

    let started = Instant::now();
    let standing = stream.read_chunk(&mut bytes).expect("стоящие часы");
    assert_eq!(
        (standing.frames_read, standing.bytes_read),
        (0, 0),
        "на стоящих часах звука нет"
    );
    assert!(started.elapsed() < Duration::from_secs(2), "чтение повисло");

    time.advance(Duration::from_millis(20) - Duration::from_nanos(1));
    assert_eq!(stream.read_chunk(&mut bytes).expect("за 1 нс").frames_read, 0);

    time.advance(Duration::from_nanos(1));
    let block = stream.read_chunk(&mut bytes).expect("в срок");
    assert_eq!(block.frames_read, AudioCaptureSpec::default().sample_rate_hz / 50);
    assert_eq!(block.timestamp_boottime_ns, 5_000_000_000);
}
