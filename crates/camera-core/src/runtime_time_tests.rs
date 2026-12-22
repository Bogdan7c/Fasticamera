//! Сроки движка на настоящем потоке камеры по ручным часам: стоящее время не даёт сроку наступить, сколько бы
//! настоящего времени ни прошло; сдвиг часов — срабатывает ровно в срок.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use camera_contract::control::CaptureIntent;
use camera_contract::ids::{CameraTarget, LensRole};
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use camera_contract::three_a::{PointRequestId, SensorPoint};
use frame_journal::JournalSink;
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;

use super::*;
use crate::backend::{BackendFailure, OpenFailure};
use crate::event::CameraEvent;
use crate::fake::FakeBackendControl;
use crate::lens_wiring::LensWiring;
use crate::state::CameraState;
use crate::three_a_status::FocusOutcome;

const WAIT: Duration = Duration::from_secs(10);
/// Задержка повтора короче настоящей паузы [`REAL_PAUSE`]: по настоящим часам повтор успел бы сработать.
const BACKOFF: Duration = Duration::from_millis(40);
/// Сколько настоящего времени даём потоку, чтобы (ошибочно) дойти до срока при стоящих часах.
const REAL_PAUSE: Duration = Duration::from_millis(150);

fn start_runtime(
    config: CameraEngineConfig,
    fake: &Arc<FakeBackendControl>,
    time: &Arc<ManualTimeSource>,
) -> (CameraRuntime, CameraHandle) {
    let wiring = ThreeAWiring::vendor(&config.three_a);
    CameraRuntime::spawn_with_journal(
        config,
        AppPresence::Foreground,
        fake.factory(),
        wiring,
        LensWiring::new(camera_contract::zoom::LensIntentChannel::new()),
        JournalSink::disabled(),
        Arc::clone(time) as SharedTimeSource,
    )
    .expect("поток камеры запускается")
}

fn manual_time() -> Arc<ManualTimeSource> {
    ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1))
}

fn open_and_stream(handle: &CameraHandle) {
    handle
        .open(CameraTarget::Role(LensRole::Wide))
        .expect("команда принята");
    handle
        .configure(StreamMode {
            raw_format: RawFormat::Raw10,
            readout: ReadoutAspect::SixteenByNine,
            frame_rate: TargetFrameRate::new(60).expect("60 к/с"),
        })
        .expect("команда принята");
    handle.start_streaming(CaptureIntent::Preview).expect("команда принята");
}

fn wait_state(handle: &CameraHandle, name: &'static str) {
    handle
        .wait_until_status(WAIT, |status| status.state.name() == name)
        .unwrap_or_else(|| panic!("состояние {name} не наступило, сейчас {}", handle.status().state.name()));
}

fn recovery_config() -> CameraEngineConfig {
    let mut config = CameraEngineConfig::default();
    config.recovery.retry_backoff_ms = vec![u64::try_from(BACKOFF.as_millis()).expect("мало")];
    config
}

/// Камера не открылась со сбоем устройства: движок ждёт повтора по таймеру.
fn start_with_failed_open(time: &Arc<ManualTimeSource>) -> (CameraRuntime, CameraHandle) {
    let fake = FakeBackendControl::new();
    fake.push_open_result(Err(OpenFailure::Backend(BackendFailure {
        operation: "open_device",
        code: 4,
        detail: "сбой устройства (fake)".to_owned(),
    })));
    let (runtime, handle) = start_runtime(recovery_config(), &fake, time);
    open_and_stream(&handle);
    wait_state(&handle, "error");
    (runtime, handle)
}

#[test]
fn recovery_retry_fires_by_the_injected_clock_and_not_by_the_real_one() {
    let time = manual_time();
    let (runtime, handle) = start_with_failed_open(&time);

    thread::sleep(REAL_PAUSE);
    assert!(matches!(handle.status().state, CameraState::Error { .. }), "часы стоят");
    time.advance(BACKOFF - Duration::from_nanos(1));
    thread::sleep(REAL_PAUSE);
    assert_eq!(
        handle.status().counters.recovery_attempts,
        0,
        "за 1 нс до срока повтора нет"
    );

    time.advance(Duration::from_nanos(1));
    wait_state(&handle, "streaming");
    assert_eq!(handle.status().counters.recovery_attempts, 1);
    assert_eq!(runtime.shutdown(WAIT), ShutdownReport::Stopped);
}

#[test]
fn focus_settle_timeout_counts_injected_time_only() {
    let time = manual_time();
    let fake = FakeBackendControl::new();
    let config = CameraEngineConfig::default();
    let timeout = Duration::from_millis(config.three_a.focus_settle_timeout_ms);
    let (runtime, handle) = start_runtime(config, &fake, &time);
    open_and_stream(&handle);
    wait_state(&handle, "streaming");
    handle.drain_events(1000);

    // HAL (fake) на триггер не отвечает, итог может дать только срок.
    let tap = handle
        .focus_and_expose_at(SensorPoint::new(0.25, 0.25).expect("точка в кадре"))
        .expect("команда принята");
    handle
        .wait_until_status(WAIT, |status| status.three_a.counters.focus_triggers_sent == 1)
        .expect("триггер отправлен");
    time.advance(timeout - Duration::from_nanos(1));
    thread::sleep(REAL_PAUSE);
    assert_eq!(
        handle.status().three_a.counters.focus_timeouts,
        0,
        "за 1 нс до срока итога нет"
    );

    time.advance(Duration::from_nanos(1));
    handle
        .wait_until_status(WAIT, |status| status.three_a.counters.focus_timeouts == 1)
        .expect("срок наступил по часам порта");
    assert!(handle.drain_events(1000).contains(&CameraEvent::FocusSettled {
        request: PointRequestId(tap.0),
        outcome: FocusOutcome::TimedOut,
    }));
    assert_eq!(runtime.shutdown(WAIT), ShutdownReport::Stopped);
}

#[test]
fn runtime_waiting_for_a_deadline_on_standing_time_stops_at_once() {
    let time = manual_time();
    let (runtime, _handle) = start_with_failed_open(&time);
    let started = Instant::now();
    assert_eq!(runtime.shutdown(WAIT), ShutdownReport::Stopped);
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
}
