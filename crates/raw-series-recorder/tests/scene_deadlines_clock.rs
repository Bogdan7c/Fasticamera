//! Сроки рекордера (первый кадр, тишина, возврат потока) идут по часам приложения: на стоящих часах не срабатывают,
//! сколько бы настоящего времени ни прошло, и срабатывают ровно в срок.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use raw_series::InterruptionCause;
use raw_series::scene::{SceneEnding, SceneStream};
use raw_series_recorder::{PrepareRefusal, SceneRecorderConfig, StopReason};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::time_source::{SystemTimeSource, TimeReadError, TimeSource};

const NANOSECOND: Duration = Duration::from_nanos(1);
const DEADLINE: Duration = Duration::from_millis(150);
/// Настоящее ожидание заметно длиннее срока: на настоящих часах он бы давно вышел.
const REAL_PAUSE: Duration = Duration::from_millis(400);

fn manual_rig(label: &str, tweak: impl FnOnce(&mut SceneRecorderConfig)) -> (SceneRig, Arc<ManualTimeSource>) {
    let time = ManualTimeSource::starting_at(
        MonotonicNanos::from_nanos(1),
        BoottimeNanos::from_nanos(CLOCK_BOOTTIME_NANOS),
    );
    let mut config = test_config();
    tweak(&mut config);
    let rig = SceneRig::with_options(
        label,
        RigOptions {
            config,
            time: time.clone(),
            ..RigOptions::default()
        },
    );
    (rig, time)
}

/// Доводит часы до срока в два шага и проверяет, что за наносекунду до него `happened` ещё ложно.
fn advance_to_deadline(time: &ManualTimeSource, happened: impl Fn() -> bool) {
    std::thread::sleep(REAL_PAUSE);
    assert!(!happened(), "часы стоят, а срок сработал");
    time.advance(DEADLINE - NANOSECOND);
    std::thread::sleep(Duration::from_millis(60));
    assert!(!happened(), "срок сработал раньше времени");
    time.advance(NANOSECOND);
}

#[test]
fn first_frame_deadline_follows_the_application_clock() {
    let (rig, time) = manual_rig("clock-first-frame", |config| config.first_frame_timeout_ms = 150);
    let silent = SceneSetup {
        silent_streams: vec![SceneStream::Main],
        ..SceneSetup::default()
    };

    let refusal = std::thread::scope(|scope| {
        let preparing = scope.spawn(|| rig.prepare("scene-silent-camera", silent).map(|_| ()));
        advance_to_deadline(&time, || preparing.is_finished());
        wait_for("подготовка отказала в срок", || {
            preparing.is_finished()
        });
        preparing.join().expect("поток prepare не упал")
    });

    assert!(
        matches!(refusal, Err(PrepareRefusal::NoFrameFromCamera { waited_ms: 150, .. })),
        "{refusal:?}"
    );
}

#[test]
fn silence_deadline_follows_the_application_clock() {
    let (rig, time) = manual_rig("clock-stall", |config| config.frame_stall_timeout_ms = 150);
    let run = rig.prepare_ok("scene-clock-stall");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);

    advance_to_deadline(&time, || run.scene.snapshot().ending.is_some());
    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert!(
        matches!(&ending, SceneEnding::CameraInterrupted { cause: InterruptionCause::Other { message } } if message.contains("кадры не приходили")),
        "{ending:?}"
    );
    finished.assert_verifies();
}

#[test]
fn stream_resume_deadline_follows_the_application_clock() {
    let (rig, time) = manual_rig("clock-resume", |config| config.stream_resume_timeout_ms = 150);
    let run = rig.prepare_ok("scene-clock-resume");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);
    rig.main.end_stream();

    advance_to_deadline(&time, || run.scene.snapshot().ending.is_some());
    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(
        ending,
        SceneEnding::CameraInterrupted {
            cause: InterruptionCause::CameraDisconnected
        }
    );
    finished.assert_verifies();
}

/// Часы, у которых метка `BOOTTIME` не читается; сроки идут как обычно.
#[derive(Debug)]
struct UnreadableBoottime;

impl TimeSource for UnreadableBoottime {
    fn instant(&self) -> std::time::Instant {
        SystemTimeSource.instant()
    }

    fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError> {
        SystemTimeSource.monotonic()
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

/// Метка начала сцены: `BOOTTIME` из общего порта, дата из порта даты; не прочитанные часы — явный ноль, не отказ.
#[test]
fn scene_start_stamp_takes_boottime_from_the_clock_and_the_date_from_the_date_port() {
    let unreadable = SceneRig::with_options(
        "clock-unreadable",
        RigOptions {
            time: Arc::new(UnreadableBoottime),
            ..RigOptions::default()
        },
    );
    for (rig, expected_boottime) in [
        (manual_rig("clock-stamp", |_| {}).0, CLOCK_BOOTTIME_NANOS),
        (unreadable, 0),
    ] {
        let run = rig.prepare_ok("scene-stamp");
        rig.start_recording(&run, 1);
        rig.main.offer_settled(2);
        let finished = rig.stop_and_finish(run, StopReason::ByUser);
        rig.assert_no_leaked_leases();

        let started = finished.reader().facts().started;
        assert_eq!(started.boottime.as_nanos(), expected_boottime);
        assert_eq!(started.wall_clock_millis, CLOCK_UNIX_MILLIS);
    }
}
