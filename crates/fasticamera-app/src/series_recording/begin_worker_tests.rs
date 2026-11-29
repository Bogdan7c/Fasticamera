//! Рабочий начала серий: порядок событий, ровно одно конечное, занятость, отмена при остановке.

use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use raw_series::{SeriesId, SeriesOutcome};
use raw_series_recorder::{RegionPlan, SeriesTarget};

use super::*;
use crate::series_recording::test_support::{FakeRecorder, last_series};

const WAIT: Duration = Duration::from_secs(10);

fn request() -> SeriesRequest {
    SeriesRequest {
        origin: raw_series::SeriesOrigin::Shutter,
        target: SeriesTarget::ByDuration(Duration::from_secs(1)),
        regions: RegionPlan::FullFrame,
    }
}

fn listener() -> (SeriesListener, Receiver<SeriesEvent>) {
    let (sender, receiver) = channel();
    (
        Box::new(move |event| {
            // Получатель живёт весь тест; отказ отправки означал бы лишнее событие после конца теста.
            let _ = sender.send(event);
        }),
        receiver,
    )
}

#[test]
fn started_then_ended_with_the_matching_result_and_nothing_after() {
    let recorder = FakeRecorder::new();
    let worker = BeginWorker::start(Arc::clone(&recorder) as _).expect("рабочий");
    recorder.will_answer(BeginOutcome::Started(SeriesId("a".to_owned())));
    let (listener, events) = listener();
    worker.try_submit(request(), listener).expect("принята");
    assert_eq!(
        events.recv_timeout(WAIT),
        Ok(SeriesEvent::Started(SeriesId("a".to_owned())))
    );
    let last = last_series("a", SeriesOutcome::Completed, 10, 0);
    recorder.finish_with(last.clone());
    assert_eq!(
        events.recv_timeout(WAIT),
        Ok(SeriesEvent::Ended(SeriesEnd::Closed(Box::new(last))))
    );
    assert!(
        events.recv_timeout(Duration::from_millis(100)).is_err(),
        "после конца событий нет"
    );
}

#[test]
fn result_of_another_series_is_reported_as_missing_not_mixed_up() {
    let recorder = FakeRecorder::new();
    let worker = BeginWorker::start(Arc::clone(&recorder) as _).expect("рабочий");
    recorder.will_answer(BeginOutcome::Started(SeriesId("mine".to_owned())));
    let (listener, events) = listener();
    worker.try_submit(request(), listener).expect("принята");
    events.recv_timeout(WAIT).expect("Started");
    recorder.finish_with(last_series("someone-else", SeriesOutcome::Completed, 3, 0));
    assert_eq!(
        events.recv_timeout(WAIT),
        Ok(SeriesEvent::Ended(SeriesEnd::ResultMissing {
            series_id: SeriesId("mine".to_owned())
        }))
    );
}

#[test]
fn refusal_is_the_only_event_and_frees_the_worker_for_the_next_request() {
    let recorder = FakeRecorder::new();
    let worker = BeginWorker::start(Arc::clone(&recorder) as _).expect("рабочий");
    recorder.will_answer(BeginOutcome::Unavailable(UnavailableReason::Cancelled));
    let (listener, events) = listener();
    worker.try_submit(request(), listener).expect("принята");
    assert_eq!(
        events.recv_timeout(WAIT),
        Ok(SeriesEvent::Refused(BeginOutcome::Unavailable(
            UnavailableReason::Cancelled
        )))
    );
    assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
    // Заявка освобождается ПОСЛЕ конечного события: короткое ожидание вместо гонки.
    let deadline = std::time::Instant::now() + WAIT;
    while worker.has_job_in_flight() {
        assert!(std::time::Instant::now() < deadline, "рабочий не освободился");
        std::thread::sleep(Duration::from_millis(2));
    }
    let (second, _events) = listener_pair();
    assert_eq!(worker.try_submit(request(), second), Ok(()));
}

fn listener_pair() -> (SeriesListener, Receiver<SeriesEvent>) {
    listener()
}

#[test]
fn dropping_the_worker_mid_series_cancels_it_instead_of_leaving_it_ownerless() {
    let recorder = FakeRecorder::new();
    let worker = BeginWorker::start(Arc::clone(&recorder) as _).expect("рабочий");
    recorder.will_answer(BeginOutcome::Started(SeriesId("a".to_owned())));
    let (listener, events) = listener();
    worker.try_submit(request(), listener).expect("принята");
    events.recv_timeout(WAIT).expect("Started");
    drop(worker);
    assert_eq!(recorder.cancels(), 1, "серия отменена при остановке рабочего");
    let Ok(SeriesEvent::Ended(SeriesEnd::Closed(last))) = events.recv_timeout(WAIT) else {
        panic!("ждали конец серии");
    };
    let raw_series_recorder::SeriesResult::Closed(summary) = &last.result else {
        panic!("ждали закрытую серию: {:?}", last.result);
    };
    assert_eq!(summary.outcome, SeriesOutcome::Cancelled);
}

/// Ждёт, пока рабочий снимет «заявка в полёте».
fn wait_until_free(worker: &BeginWorker) {
    let deadline = std::time::Instant::now() + WAIT;
    while worker.has_job_in_flight() {
        assert!(std::time::Instant::now() < deadline, "рабочий не освободился");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Рекордер, чей первый `begin` падает паникой; остальное — как у подставного.
struct PanicsOnFirstBegin {
    inner: Arc<FakeRecorder>,
    panicked: AtomicBool,
}

impl SeriesRecorderPort for PanicsOnFirstBegin {
    fn begin(&self, request: SeriesRequest) -> BeginOutcome {
        assert!(
            self.panicked.swap(true, Ordering::SeqCst),
            "намеренная паника рекордера в begin"
        );
        self.inner.begin(request)
    }

    fn status(&self) -> RecorderStatus {
        self.inner.status()
    }

    fn wait_idle(&self, timeout: Duration) -> bool {
        self.inner.wait_idle(timeout)
    }

    fn cancel(&self) {
        self.inner.cancel();
    }
}

#[test]
fn panic_in_begin_gives_one_terminal_event_and_the_worker_serves_the_next_request() {
    let fake = FakeRecorder::new();
    let recorder = Arc::new(PanicsOnFirstBegin {
        inner: Arc::clone(&fake),
        panicked: AtomicBool::new(false),
    });
    let worker = BeginWorker::start(recorder as _).expect("рабочий");
    let (first, first_events) = listener();
    worker.try_submit(request(), first).expect("принята");
    assert_eq!(
        first_events.recv_timeout(WAIT),
        Ok(SeriesEvent::Refused(BeginOutcome::Unavailable(
            UnavailableReason::RecorderStopped
        ))),
        "заявка не осталась без конечного события"
    );
    assert!(first_events.recv_timeout(Duration::from_millis(100)).is_err());
    wait_until_free(&worker);
    // Поток жив: следующая заявка принимается и доводится до конца.
    fake.will_answer(BeginOutcome::Started(SeriesId("next".to_owned())));
    let (second, second_events) = listener();
    worker.try_submit(request(), second).expect("следующая принята");
    assert_eq!(
        second_events.recv_timeout(WAIT),
        Ok(SeriesEvent::Started(SeriesId("next".to_owned())))
    );
}

#[test]
fn panic_in_the_started_listener_cancels_the_series_and_still_ends_the_request_once() {
    let recorder = FakeRecorder::new();
    let worker = BeginWorker::start(Arc::clone(&recorder) as _).expect("рабочий");
    recorder.will_answer(BeginOutcome::Started(SeriesId("a".to_owned())));
    let (sender, events) = channel();
    let mut first_call = true;
    worker
        .try_submit(
            request(),
            Box::new(move |event| {
                assert!(
                    !std::mem::take(&mut first_call),
                    "намеренная паника слушателя на Started"
                );
                let _ = sender.send(event);
            }),
        )
        .expect("принята");
    assert_eq!(
        events.recv_timeout(WAIT),
        Ok(SeriesEvent::Ended(SeriesEnd::ResultMissing {
            series_id: SeriesId("a".to_owned())
        }))
    );
    assert_eq!(recorder.cancels(), 1, "серия без хозяина отменена");
    assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
    wait_until_free(&worker);
}

#[test]
fn queued_job_is_refused_when_the_worker_is_stopping_and_never_begins() {
    let recorder = FakeRecorder::new();
    let stop = AtomicBool::new(true);
    let context = JobContext {
        recorder: &*recorder,
        stop_requested: &stop,
    };
    let (listener, events) = listener();
    let job = Job {
        request: request(),
        listener,
        cancel: CancelProbe {
            generation: Arc::new(AtomicU64::new(0)),
            submitted_at: 0,
        },
    };
    run_job(&context, job);
    assert_eq!(
        events.try_recv(),
        Ok(SeriesEvent::Refused(BeginOutcome::Unavailable(
            UnavailableReason::RecorderStopped
        )))
    );
    assert!(events.try_recv().is_err(), "ровно одно конечное событие");
    assert_eq!(recorder.begin_calls(), 0, "при остановке новая серия не начинается");
}

#[test]
fn job_cancelled_before_it_reaches_begin_is_refused_and_no_series_starts() {
    let recorder = FakeRecorder::new();
    let stop = AtomicBool::new(false);
    let context = JobContext {
        recorder: &*recorder,
        stop_requested: &stop,
    };
    let generation = Arc::new(AtomicU64::new(0));
    let (listener, events) = listener();
    let job = Job {
        request: request(),
        listener,
        cancel: CancelProbe {
            generation: Arc::clone(&generation),
            submitted_at: 0,
        },
    };
    // Отмена пришла, пока заявка стояла в канале.
    generation.fetch_add(1, Ordering::SeqCst);
    run_job(&context, job);
    assert_eq!(
        events.try_recv(),
        Ok(SeriesEvent::Refused(BeginOutcome::Unavailable(
            UnavailableReason::Cancelled
        )))
    );
    assert_eq!(recorder.begin_calls(), 0, "отменённая заявка до begin не дошла");
}

#[test]
fn cancel_in_flight_while_begin_waits_for_a_frame_ends_the_series_as_cancelled() {
    let recorder = FakeRecorder::new();
    let worker = BeginWorker::start(Arc::clone(&recorder) as _).expect("рабочий");
    recorder.hold_begin();
    recorder.will_answer(BeginOutcome::Started(SeriesId("a".to_owned())));
    let (listener, events) = listener();
    worker.try_submit(request(), listener).expect("принята");
    recorder.wait_for_begin_calls(1);
    worker.cancel_in_flight();
    recorder.release_begin();
    assert_eq!(
        events.recv_timeout(WAIT),
        Ok(SeriesEvent::Started(SeriesId("a".to_owned())))
    );
    let Ok(SeriesEvent::Ended(SeriesEnd::Closed(last))) = events.recv_timeout(WAIT) else {
        panic!("ждали конец серии");
    };
    let raw_series_recorder::SeriesResult::Closed(summary) = &last.result else {
        panic!("ждали закрытую серию");
    };
    assert_eq!(summary.outcome, SeriesOutcome::Cancelled);
}

#[test]
fn cancel_without_a_job_in_flight_leaves_the_recorder_alone_and_later_jobs_unaffected() {
    let recorder = FakeRecorder::new();
    let worker = BeginWorker::start(Arc::clone(&recorder) as _).expect("рабочий");
    worker.cancel_in_flight();
    assert_eq!(recorder.cancels(), 0, "чужую серию не трогаем");
    recorder.will_answer(BeginOutcome::Started(SeriesId("a".to_owned())));
    let (listener, events) = listener();
    worker.try_submit(request(), listener).expect("принята");
    assert_eq!(
        events.recv_timeout(WAIT),
        Ok(SeriesEvent::Started(SeriesId("a".to_owned()))),
        "холостая отмена не отравила следующую заявку"
    );
}
