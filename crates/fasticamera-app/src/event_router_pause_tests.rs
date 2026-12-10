//! Тесты порядка паузы: запись просится остановиться раньше выпуска камеры, отложенный выпуск, путь под пикером.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use camera_core::CommandId;

use super::*;

/// Общий журнал вызовов портов: по нему проверяется порядок.
type CallLog = Rc<RefCell<Vec<&'static str>>>;

struct FakeRecording {
    log: CallLog,
    settle: Cell<RecordingSettle>,
}

impl RecordingPausePort for FakeRecording {
    fn request_stop_for_pause(&self) {
        self.log.borrow_mut().push("recording_stop_requested");
    }

    fn settle(&self) -> RecordingSettle {
        self.settle.get()
    }
}

struct FakeCamera {
    log: CallLog,
}

impl CameraPausePort for FakeCamera {
    fn release_for_pause(&self) -> CameraDispatch {
        self.log.borrow_mut().push("camera_released");
        CameraDispatch::Sent(CommandId(7))
    }
}

fn fakes(settle: RecordingSettle) -> (CallLog, FakeRecording, FakeCamera) {
    let log: CallLog = Rc::default();
    let recording = FakeRecording {
        log: Rc::clone(&log),
        settle: Cell::new(settle),
    };
    let camera = FakeCamera { log: Rc::clone(&log) };
    (log, recording, camera)
}

fn sequencer() -> PauseSequencer {
    PauseSequencer::new(PauseSequenceConfig {
        recording_finalize_grace: Duration::from_secs(4),
    })
}

#[test]
fn recording_stop_is_requested_before_camera_release() {
    let (log, recording, camera) = fakes(RecordingSettle::Settled);
    let mut pause = sequencer();

    let step = pause.on_paused(PauseCause::LeftForeground, Instant::now(), &recording, &camera);

    assert_eq!(step, PauseStep::CameraReleased(CameraDispatch::Sent(CommandId(7))));
    assert_eq!(*log.borrow(), vec!["recording_stop_requested", "camera_released"]);
    assert_eq!(pause.counters().released_immediately, 1);
}

#[test]
fn finalizing_recording_defers_camera_release_until_it_settles() {
    let (log, recording, camera) = fakes(RecordingSettle::Finalizing);
    let mut pause = sequencer();
    let paused_at = Instant::now();

    let step = pause.on_paused(PauseCause::LeftForeground, paused_at, &recording, &camera);
    assert_eq!(step, PauseStep::ReleaseDeferredUntilRecordingSettles);
    // Пока файл дописывается, камера не трогается ни на паузе, ни на тиках.
    assert_eq!(
        pause.on_tick(paused_at + Duration::from_secs(1), &recording, &camera),
        None
    );
    assert_eq!(*log.borrow(), vec!["recording_stop_requested"]);

    recording.settle.set(RecordingSettle::Settled);
    let released = pause.on_tick(paused_at + Duration::from_secs(2), &recording, &camera);

    assert_eq!(
        released,
        Some(DeferredRelease::RecordingSettled(CameraDispatch::Sent(CommandId(7))))
    );
    assert_eq!(*log.borrow(), vec!["recording_stop_requested", "camera_released"]);
    // Выпуск единственный: следующие тики ничего не шлют.
    assert_eq!(
        pause.on_tick(paused_at + Duration::from_secs(3), &recording, &camera),
        None
    );
    assert_eq!(pause.counters().released_after_recording_settled, 1);
}

#[test]
fn stuck_finalization_releases_camera_when_grace_expires() {
    let (log, recording, camera) = fakes(RecordingSettle::Finalizing);
    let mut pause = sequencer();
    let paused_at = Instant::now();
    pause.on_paused(PauseCause::LeftForeground, paused_at, &recording, &camera);

    assert_eq!(
        pause.on_tick(paused_at + Duration::from_millis(3_999), &recording, &camera),
        None
    );
    let released = pause.on_tick(paused_at + Duration::from_secs(4), &recording, &camera);

    assert_eq!(
        released,
        Some(DeferredRelease::GraceExpired(CameraDispatch::Sent(CommandId(7))))
    );
    assert_eq!(*log.borrow(), vec!["recording_stop_requested", "camera_released"]);
    assert_eq!(pause.counters().released_by_grace_expiry, 1);
}

#[test]
fn resume_before_finalization_cancels_deferred_release() {
    let (log, recording, camera) = fakes(RecordingSettle::Finalizing);
    let mut pause = sequencer();
    let paused_at = Instant::now();
    pause.on_paused(PauseCause::LeftForeground, paused_at, &recording, &camera);

    assert_eq!(pause.on_resumed(), ResumeAfterPause::DeferredReleaseCancelled);
    recording.settle.set(RecordingSettle::Settled);

    // Приложение снова на переднем плане: отпускать камеру нельзя.
    assert_eq!(
        pause.on_tick(paused_at + Duration::from_secs(10), &recording, &camera),
        None
    );
    assert_eq!(*log.borrow(), vec!["recording_stop_requested"]);
    assert_eq!(pause.on_resumed(), ResumeAfterPause::NothingPending);
}

#[test]
fn own_picker_pause_releases_camera_and_is_counted_separately() {
    let (log, recording, camera) = fakes(RecordingSettle::Settled);
    let mut pause = sequencer();

    let cause = PauseCause::OwnSafPicker {
        request: SafPickRequestId(3),
    };
    assert_eq!(cause.camera_on_pause(), CameraOnPause::Release);
    let step = pause.on_paused(cause, Instant::now(), &recording, &camera);

    assert_eq!(step, PauseStep::CameraReleased(CameraDispatch::Sent(CommandId(7))));
    assert_eq!(*log.borrow(), vec!["recording_stop_requested", "camera_released"]);
    let counters = pause.counters();
    assert_eq!((counters.pauses_own_picker, counters.pauses_left_foreground), (1, 0));
}

#[test]
fn second_pause_after_an_immediate_release_does_not_leave_a_stale_pending_release() {
    // Первая пауза: запись дописывается, выпуск отложен. Вторая пауза застаёт запись уже дописанной.
    let (log, recording, camera) = fakes(RecordingSettle::Finalizing);
    let mut pause = sequencer();
    let paused_at = Instant::now();
    pause.on_paused(PauseCause::LeftForeground, paused_at, &recording, &camera);
    recording.settle.set(RecordingSettle::Settled);

    let step = pause.on_paused(
        PauseCause::LeftForeground,
        paused_at + Duration::from_secs(1),
        &recording,
        &camera,
    );
    assert_eq!(step, PauseStep::CameraReleased(CameraDispatch::Sent(CommandId(7))));

    // Следующий тик ничего не выпускает: отложенного выпуска больше нет.
    assert_eq!(
        pause.on_tick(paused_at + Duration::from_secs(2), &recording, &camera),
        None
    );
    let released = log.borrow().iter().filter(|call| **call == "camera_released").count();
    assert_eq!(released, 1, "камера отпущена ровно один раз: {:?}", log.borrow());
    let counters = pause.counters();
    assert_eq!(counters.released_immediately, 1);
    assert_eq!(counters.released_after_recording_settled, 0);
}

#[test]
fn second_pause_while_finalizing_does_not_extend_the_grace_deadline() {
    let (_log, recording, camera) = fakes(RecordingSettle::Finalizing);
    let mut pause = sequencer();
    let first = Instant::now();
    pause.on_paused(PauseCause::LeftForeground, first, &recording, &camera);
    // Вторая пауза через 3 с: срок (4 с) считается от первой, а не от неё.
    pause.on_paused(
        PauseCause::LeftForeground,
        first + Duration::from_secs(3),
        &recording,
        &camera,
    );

    let released = pause.on_tick(first + Duration::from_secs(4), &recording, &camera);
    assert_eq!(
        released,
        Some(DeferredRelease::GraceExpired(CameraDispatch::Sent(CommandId(7)))),
        "срок вышел через 4 с после первой паузы"
    );
}
