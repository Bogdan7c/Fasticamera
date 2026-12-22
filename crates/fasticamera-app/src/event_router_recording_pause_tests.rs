//! Пауза приложения во время видеозаписи на настоящем маршрутизаторе: камера уходит в фон только после того, как
//! служба видеозаписи дописала файл (`Idle`), или по сроку `PauseSequenceConfig::recording_finalize_grace`.

use std::sync::Mutex;

use camera_contract::control::CaptureIntent;
use camera_contract::ids::{CameraTarget, LensRole};
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};
use camera_core::{CameraState, ClosedReason};
use video_contract::{RecordingState, VideoStopReason};

use super::*;
use crate::event_router::pause::RecordingSettle;
use crate::video_control::PreviewHold;
use crate::video_recording::VideoInterruptSignal;

/// Поддельная служба видеозаписи: состояние записи и взвод превью задаёт тест.
#[derive(Default)]
struct FakeRecordingState {
    state: Mutex<RecordingState>,
    preview: Mutex<PreviewHold>,
    /// Собственный сигнал «службы»: запасной путь просьбы остановиться.
    own_signal: VideoInterruptSignal,
}

impl FakeRecordingState {
    fn set(&self, state: RecordingState) {
        *self.state.lock().expect("замок фейка") = state;
    }

    fn set_preview(&self, hold: PreviewHold) {
        *self.preview.lock().expect("замок фейка") = hold;
    }
}

impl RecordingStateSource for FakeRecordingState {
    fn recording_state(&self) -> RecordingState {
        self.state.lock().expect("замок фейка").clone()
    }

    fn video_preview_hold(&self) -> PreviewHold {
        *self.preview.lock().expect("замок фейка")
    }

    fn own_stop_signal(&self) -> VideoInterruptSignal {
        self.own_signal.clone()
    }
}

/// Маршрутизатор с fake-камерой в потоке, сигналом прерывания и поддельным состоянием записи.
fn recording_harness(grace: Duration) -> (Harness, Arc<FakeRecordingState>, VideoInterruptSignal) {
    let mut harness = harness(ScenarioConfig::default());
    harness.router.set_pause_sequence_config(PauseSequenceConfig {
        recording_finalize_grace: grace,
    });
    let recording = Arc::new(FakeRecordingState::default());
    harness.router.set_recording_state_source(recording.clone());
    let signal = VideoInterruptSignal::new();
    harness.router.set_video_interrupt(Some(signal.clone()));
    harness.deliver(ShellEvent::Resumed);
    stream_wide(&harness);
    (harness, recording, signal)
}

/// Камера открыта и идёт поток — чтобы выпуск на паузе было видно по закрытому устройству.
fn stream_wide(harness: &Harness) {
    let handle = harness.rig().handle();
    handle.open(CameraTarget::Role(LensRole::Wide)).expect("open");
    handle
        .configure(StreamMode {
            raw_format: RawFormat::Raw10,
            readout: ReadoutAspect::FourByThree,
            frame_rate: TargetFrameRate::new(30).expect("30 к/с"),
        })
        .expect("configure");
    handle.start_streaming(CaptureIntent::Preview).expect("start");
    harness.rig().wait_streaming();
}

/// Тик маршрутизатора без событий (на паузе события не приходят — отложенный выпуск ведёт тик).
fn idle_tick(harness: &mut Harness) {
    assert_eq!(harness.router.step(Duration::from_millis(1)), RouterStep::Idle);
}

#[test]
fn pause_during_recording_keeps_the_camera_until_the_file_is_finalized() {
    let (mut harness, recording, signal) = recording_harness(Duration::from_secs(60));
    recording.set(RecordingState::Recording);

    harness.deliver(ShellEvent::Paused);

    // Запись попросили остановиться, но камеру не отпустили: файл ещё пишется.
    assert_eq!(signal.take(), Some(VideoStopReason::LifecycleInterrupted));
    let counters = harness.router.pause_sequence_counters();
    assert_eq!(counters.released_immediately, 0);
    assert!(
        harness.rig().control.is_device_open(),
        "камера держится, пока файл дописывается"
    );

    // Рекордер финализирует контейнер — камера всё ещё держится.
    recording.set(RecordingState::Stopping);
    idle_tick(&mut harness);
    assert!(harness.rig().control.is_device_open());
    assert_eq!(
        harness
            .router
            .pause_sequence_counters()
            .released_after_recording_settled,
        0
    );

    // Файл дописан (`Idle`): следующий тик отпускает камеру.
    recording.set(RecordingState::Idle);
    idle_tick(&mut harness);
    let counters = harness.router.pause_sequence_counters();
    assert_eq!(counters.released_after_recording_settled, 1);
    assert_eq!(counters.released_by_grace_expiry, 0);
    let closed = harness.rig().wait_state("closed");
    assert_eq!(
        closed.state,
        CameraState::Closed {
            reason: ClosedReason::AppInBackground
        }
    );
}

#[test]
fn pause_with_an_armed_video_preview_releases_the_camera_only_after_the_service_disarms_it() {
    let (mut harness, recording, _signal) = recording_harness(Duration::from_secs(60));
    // Запись не шла, но превью VIDEO взведено: камера под видео (4:3, частота, OIS, 3A).
    recording.set(RecordingState::Idle);
    recording.set_preview(PreviewHold::Held);

    harness.deliver(ShellEvent::Paused);
    assert_eq!(harness.router.pause_sequence_counters().released_immediately, 0);
    assert!(
        harness.rig().control.is_device_open(),
        "камера держится, пока взвод не снят"
    );

    // Служба сняла взвод (камера вернулась к базе) — следующий тик отпускает камеру.
    recording.set_preview(PreviewHold::Released);
    idle_tick(&mut harness);
    assert_eq!(
        harness
            .router
            .pause_sequence_counters()
            .released_after_recording_settled,
        1
    );
    harness.rig().wait_state("closed");
}

#[test]
fn grace_expiry_releases_the_camera_even_if_the_recorder_never_settles() {
    const GRACE: Duration = Duration::from_millis(30);
    let (mut harness, recording, _signal) = recording_harness(GRACE);
    let time = manual_time(&mut harness);
    recording.set(RecordingState::Stopping);

    harness.deliver(ShellEvent::Paused);
    assert!(harness.rig().control.is_device_open());

    // Настоящего времени прошло вдвое больше льготы, а часы приложения стоят: камеру держим.
    std::thread::sleep(GRACE * 2);
    idle_tick(&mut harness);
    time.advance(GRACE - Duration::from_nanos(1));
    idle_tick(&mut harness);
    assert_eq!(harness.router.pause_sequence_counters().released_by_grace_expiry, 0);
    assert!(harness.rig().control.is_device_open());

    time.advance(Duration::from_nanos(1));
    idle_tick(&mut harness);
    let counters = harness.router.pause_sequence_counters();
    assert_eq!(counters.released_by_grace_expiry, 1);
    assert_eq!(counters.released_after_recording_settled, 0);
    harness.rig().wait_state("closed");
    assert!(
        !harness.rig().control.is_device_open(),
        "по сроку камера отпущена всё равно"
    );
}

#[test]
fn resume_before_finalization_cancels_the_deferred_release() {
    let (mut harness, recording, _signal) = recording_harness(Duration::from_secs(60));
    recording.set(RecordingState::Recording);

    harness.deliver(ShellEvent::Paused);
    harness.deliver(ShellEvent::Resumed);
    recording.set(RecordingState::Idle);
    idle_tick(&mut harness);

    let counters = harness.router.pause_sequence_counters();
    assert_eq!(counters.deferred_release_cancelled_by_resume, 1);
    assert_eq!(counters.released_after_recording_settled, 0);
    assert!(harness.rig().control.is_device_open(), "камеру так и не отпускали");
}

#[test]
fn recording_state_maps_to_settle_for_every_state() {
    assert_eq!(
        RecordingSettle::of_recording_state(&RecordingState::Idle),
        RecordingSettle::Settled
    );
    assert_eq!(
        RecordingSettle::of_recording_state(&RecordingState::Failed(VideoStopReason::LifecycleInterrupted)),
        RecordingSettle::Settled
    );
    for active in [
        RecordingState::Recording,
        RecordingState::Paused,
        RecordingState::Stopping,
    ] {
        assert_eq!(
            RecordingSettle::of_recording_state(&active),
            RecordingSettle::Finalizing,
            "{active:?}"
        );
    }
}

#[test]
fn pause_during_recording_without_a_router_signal_stops_it_through_the_service_signal() {
    let (mut harness, recording, router_signal) = recording_harness(Duration::from_secs(60));
    harness.router.set_video_interrupt(None);
    recording.set(RecordingState::Recording);

    harness.deliver(ShellEvent::Paused);

    assert_eq!(
        recording.own_signal.take(),
        Some(VideoStopReason::LifecycleInterrupted),
        "своего сигнала у маршрутизатора нет — просьба идёт через службу, а не пропадает"
    );
    assert_eq!(
        router_signal.take(),
        None,
        "снятый сигнал маршрутизатора не использовался"
    );
    assert!(
        harness.rig().control.is_device_open(),
        "камера держится, пока запись дописывается"
    );
}
