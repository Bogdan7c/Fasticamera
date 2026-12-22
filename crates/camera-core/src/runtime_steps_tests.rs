//! Поток камеры за очередью ходов (`sim-10`): всё, что подано между двумя `settle`, движок разбирает внутри
//! следующего `settle`, в одном и том же порядке, а сроки идут только по часам водителя.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use camera_contract::control::CaptureIntent;
use camera_contract::fixtures::camera_id;
use camera_contract::ids::{CameraTarget, LensRole};
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use frame_journal::JournalSink;
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};

use super::*;
use crate::backend::{BackendEvent, BackendFailure, CameraAvailability, OpenFailure};
use crate::fake::FakeBackendControl;
use crate::lens_wiring::LensWiring;

const BACKOFF: Duration = Duration::from_millis(40);
const REPEATS: u64 = 20;

/// Настоящая задержка, разная от прогона к прогону: имитирует занятый процессор.
struct Jitter(u64);

impl Jitter {
    fn pause(&mut self) {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        thread::sleep(Duration::from_micros((self.0 >> 40) % 2_000));
    }
}

/// Что видно снаружи после очередной тишины.
fn observe(handle: &CameraHandle) -> String {
    let status = handle.status();
    format!(
        "{} attempts={} events={:?}",
        status.state.name(),
        status.counters.recovery_attempts,
        handle.drain_events(1000)
    )
}

/// Один прогон сценария: сбой открытия, повтор по сроку, кадры, отключение и освобождение камеры.
fn run_scenario(seed: u64) -> Vec<String> {
    let mut jitter = Jitter(seed);
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
    let table = TurnTable::new(
        time.clone(),
        TurnLimits {
            longest_turn: Duration::from_secs(20),
            most_rounds: 1000,
        },
    );
    let _dismiss = DismissOnDrop(Arc::clone(&table));

    let fake = FakeBackendControl::new();
    fake.push_open_result(Err(OpenFailure::Backend(BackendFailure {
        operation: "open_device",
        code: 4,
        detail: "сбой устройства (fake)".to_owned(),
    })));
    let mut config = CameraEngineConfig::default();
    config.recovery.retry_backoff_ms = vec![u64::try_from(BACKOFF.as_millis()).expect("мало")];

    // Поток камеры создаёт участник очереди — так он получает место за столом.
    let (ready, started) = mpsc::channel();
    let (factory, clock) = (fake.factory(), Arc::clone(&time) as SharedTimeSource);
    let root = table
        .spawn("root", move || {
            let wiring = ThreeAWiring::vendor(&config.three_a);
            let spawned = CameraRuntime::spawn_with_journal(
                config,
                AppPresence::Foreground,
                factory,
                wiring,
                LensWiring::new(camera_contract::zoom::LensIntentChannel::new()),
                JournalSink::disabled(),
                clock,
            )
            .expect("поток камеры запускается");
            ready.send(spawned).expect("тест ждёт");
        })
        .expect("корень");
    table.settle().expect("старт");
    root.join().expect("корень");
    let (runtime, handle) = started.try_recv().expect("камера запущена");

    let mut seen = Vec::new();
    let mut step = |jitter: &mut Jitter| {
        jitter.pause();
        table.settle().expect("тишина");
        seen.push(observe(&handle));
    };

    handle
        .open(CameraTarget::Role(LensRole::Wide))
        .expect("команда принята");
    jitter.pause();
    handle
        .configure(StreamMode {
            raw_format: RawFormat::Raw10,
            readout: ReadoutAspect::SixteenByNine,
            frame_rate: TargetFrameRate::new(60).expect("60 к/с"),
        })
        .expect("команда принята");
    handle.start_streaming(CaptureIntent::Preview).expect("команда принята");
    step(&mut jitter);
    // Настоящее время идёт, часы водителя стоят: повтора быть не должно.
    thread::sleep(BACKOFF + Duration::from_millis(10));
    step(&mut jitter);
    time.advance(BACKOFF - Duration::from_nanos(1));
    step(&mut jitter);
    time.advance(Duration::from_nanos(1));
    step(&mut jitter);
    fake.complete_frames(3, Duration::from_millis(16));
    step(&mut jitter);
    fake.disconnect_current_device();
    step(&mut jitter);
    // Камера снова свободна: колбэк платформы между шагами.
    fake.send_event(BackendEvent::CameraAvailability {
        camera: camera_id("2"),
        availability: CameraAvailability::Available,
    });
    step(&mut jitter);

    table.dismiss();
    assert_eq!(runtime.shutdown(Duration::from_secs(10)), ShutdownReport::Stopped);
    seen
}

#[test]
fn engine_answers_within_one_settle_and_repeats_bit_for_bit() {
    let first = run_scenario(1);
    let states: Vec<&str> = first
        .iter()
        .map(|line| line.split_whitespace().next().expect("имя"))
        .collect();
    // Итог виден сразу после `settle`, без ожиданий по настоящим часам; срок срабатывает ровно по часам водителя.
    assert_eq!(states[..4], ["error", "error", "error", "streaming"], "{first:#?}");
    assert!(first[2].contains("attempts=0"), "{}", first[2]);
    assert!(first[3].contains("attempts=1"), "{}", first[3]);
    assert_ne!(states[5], "streaming", "отключение разобрано в том же шаге: {first:#?}");
    assert_eq!(states[6], "streaming", "событие разобрано в том же шаге: {first:#?}");
    for seed in 2..=REPEATS {
        assert_eq!(run_scenario(seed), first, "прогон {seed}");
    }
}

#[test]
fn waiting_for_a_status_follows_the_drivers_clock() {
    const LIMIT: Duration = Duration::from_millis(10);
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
    let table = TurnTable::new(
        time.clone(),
        TurnLimits {
            longest_turn: Duration::from_secs(20),
            most_rounds: 100,
        },
    );
    let _dismiss = DismissOnDrop(Arc::clone(&table));
    let fake = FakeBackendControl::new();
    let (runtime, handle) =
        CameraRuntime::spawn(CameraEngineConfig::default(), AppPresence::Foreground, fake.factory())
            .expect("поток камеры запускается");

    let (report, outcome) = mpsc::channel();
    table
        .spawn("waiter", move || {
            let found = handle.wait_until_status(LIMIT, |status| status.state.name() == "streaming");
            report.send(found.is_some()).expect("тест ждёт");
        })
        .expect("поток");
    table.settle().expect("старт");
    thread::sleep(LIMIT * 3);
    table.settle().expect("часы стоят");
    assert!(outcome.try_recv().is_err(), "настоящее время предел не двигает");
    time.advance(LIMIT);
    table.settle().expect("предел");
    assert_eq!(outcome.try_recv(), Ok(false));
    assert_eq!(runtime.shutdown(Duration::from_secs(10)), ShutdownReport::Stopped);
}
