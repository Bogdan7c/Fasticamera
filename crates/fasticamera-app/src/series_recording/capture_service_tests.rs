//! Сервис затвора REC: заявка не блокирует, события серии становятся ответами экрана (`Secured`, затем РОВНО один
//! `Finished`), отказы называют причину, занятость различается.

use std::time::Duration;

use camera_contract::ids::LensFacing;
use camera_contract::zoom::{ZoomCatalog, ZoomFraming, ZoomRatio};
use camera_screen::settings::{AspectRatio, FlashMode, RawCapture};
use camera_screen::shutter::{CaptureFailureReason, PrimaryFormat};
use raw_series::{InterruptionCause, SeriesOrigin, SeriesOutcome};
use raw_series_recorder::{BeginOutcome, RegionPlan, SeriesTarget, UnavailableReason};
use shell_contract::orientation::DeviceOrientation;

use super::*;
use crate::camera_screen_input::{ScreenInput, ScreenInputReceiver, screen_input_channel};
use crate::series_recording::test_support::{FakeRecorder, last_series};

struct FixedLength(Duration);

impl SeriesLengthSource for FixedLength {
    fn series_length(&self) -> Duration {
        self.0
    }
}

fn shot(id: u64) -> ShotRequest {
    ShotRequest {
        request: ShotRequestId(id),
        pressed_at: MonotonicNanos::from_nanos(0),
        framing: ZoomFraming {
            aspect: AspectRatio::FourByThree.crop_aspect(),
            facing: LensFacing::Back,
            ratio: ZoomRatio::ONE,
            catalog: Arc::new(ZoomCatalog::default()),
        },
        orientation: DeviceOrientation::Portrait,
        primary_format: PrimaryFormat::Heif,
        flash: FlashMode::Off,
        raw: RawCapture::Off,
        aspect: AspectRatio::FourByThree,
    }
}

struct Rig {
    recorder: Arc<FakeRecorder>,
    service: RawSeriesCaptureService,
    receiver: ScreenInputReceiver,
    refusals: Arc<RefusalNotes>,
}

fn rig() -> Rig {
    let recorder = FakeRecorder::new();
    let worker = Arc::new(BeginWorker::start(Arc::clone(&recorder) as _).expect("рабочий"));
    let (sender, receiver) = screen_input_channel(16);
    let slot = Arc::new(CaptureCompletionSlot::default());
    slot.attach(sender.injector());
    let refusals = Arc::new(RefusalNotes::default());
    let service = RawSeriesCaptureService::new(
        worker,
        Arc::new(FixedLength(Duration::from_secs(3))),
        slot,
        Arc::clone(&refusals),
    );
    // Отправитель живёт, пока жив экран: держим его в статике потока теста через утечку нельзя, поэтому клонируем канал в замыкание.
    std::mem::forget(sender);
    Rig {
        recorder,
        service,
        receiver,
        refusals,
    }
}

/// Ждёт ровно `count` ответов экрану (с запасом по времени) и возвращает их по порядку.
fn wait_for_answers(receiver: &mut ScreenInputReceiver, count: usize) -> Vec<ScreenInput> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut answers = Vec::new();
    while answers.len() < count {
        match receiver.try_next() {
            Some(answer) => answers.push(answer),
            None => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "ответов экрану {} из {count}",
                    answers.len()
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
    answers
}

fn secured(id: u64) -> ScreenInput {
    ScreenInput::action(ScreenAction::CaptureSecured {
        request: ShotRequestId(id),
    })
}

fn finished(id: u64, outcome: CaptureOutcome) -> ScreenInput {
    ScreenInput::action(ScreenAction::CaptureFinished {
        request: ShotRequestId(id),
        outcome,
    })
}

fn submit(rig: &Rig, id: u64) -> SubmitOutcome {
    rig.service.submit(
        shot(id),
        crate::look_test_support::neutral_recipe(),
        MonotonicNanos::from_nanos(0),
    )
}

#[test]
fn started_series_secures_then_saves_exactly_once_and_uses_the_current_series_length() {
    let mut rig = rig();
    rig.recorder
        .will_answer(BeginOutcome::Started(raw_series::SeriesId("s1".to_owned())));
    assert_eq!(
        submit(&rig, 7),
        SubmitOutcome::Accepted,
        "заявка принята без ожидания первого кадра"
    );
    assert_eq!(wait_for_answers(&mut rig.receiver, 1), vec![secured(7)]);
    // Пока серия идёт, итога экрану нет.
    assert!(rig.receiver.try_next().is_none());

    rig.recorder
        .finish_with(last_series("s1", SeriesOutcome::CompletedWithSkips, 170, 10));
    assert_eq!(
        wait_for_answers(&mut rig.receiver, 1),
        vec![finished(7, CaptureOutcome::Saved)]
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(rig.receiver.try_next().is_none(), "второго Finished быть не должно");

    let requests = rig.recorder.begun_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].origin, SeriesOrigin::Shutter);
    assert_eq!(requests[0].target, SeriesTarget::ByDuration(Duration::from_secs(3)));
    assert_eq!(requests[0].regions, RegionPlan::FullFrame);
}

#[test]
fn begin_refusal_finishes_with_a_named_failure_and_leaves_a_plate_note() {
    let mut rig = rig();
    rig.recorder.will_answer(BeginOutcome::NotEnoughSpace {
        free_bytes: 1,
        needed_bytes: 2,
    });
    assert_eq!(submit(&rig, 1), SubmitOutcome::Accepted);
    assert_eq!(
        wait_for_answers(&mut rig.receiver, 1),
        vec![finished(1, CaptureOutcome::Failed(CaptureFailureReason::Storage))],
        "без Secured: серия не началась"
    );
    let note = rig
        .refusals
        .current(std::time::Instant::now(), Duration::from_secs(5))
        .expect("причина на плашке");
    assert!(note.detail().contains("не хватило места"), "{}", note.detail());

    rig.recorder
        .will_answer(BeginOutcome::Unavailable(UnavailableReason::NoFrameArrived {
            waited: Duration::from_secs(2),
        }));
    wait_idle_worker(&rig);
    assert_eq!(submit(&rig, 2), SubmitOutcome::Accepted);
    assert_eq!(
        wait_for_answers(&mut rig.receiver, 1),
        vec![finished(2, CaptureOutcome::Failed(CaptureFailureReason::Camera))]
    );
}

/// Ждёт, пока рабочий отдал конечное событие прошлой заявки (иначе следующая получит `Busy`).
fn wait_idle_worker(rig: &Rig) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while rig.service.worker.has_job_in_flight() {
        assert!(std::time::Instant::now() < deadline, "рабочий не освободился");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn second_press_while_a_request_is_in_flight_or_recorder_is_busy_is_rejected_as_busy() {
    let mut rig = rig();
    rig.recorder
        .will_answer(BeginOutcome::Started(raw_series::SeriesId("s1".to_owned())));
    assert_eq!(submit(&rig, 1), SubmitOutcome::Accepted);
    assert_eq!(wait_for_answers(&mut rig.receiver, 1), vec![secured(1)]);
    assert_eq!(
        submit(&rig, 2),
        SubmitOutcome::Rejected(SubmitRejection::Busy),
        "заявка ещё не закрыта"
    );
    assert_eq!(rig.recorder.begin_calls(), 1, "рекордер вторую заявку не видел");

    rig.recorder
        .finish_with(last_series("s1", SeriesOutcome::Completed, 180, 0));
    assert_eq!(
        wait_for_answers(&mut rig.receiver, 1),
        vec![finished(1, CaptureOutcome::Saved)]
    );
    wait_idle_worker(&rig);

    // Чужая серия (начата мимо рабочего) тоже занимает рекордер: отказ БЕЗ обращения к begin.
    rig.recorder.pretend_recording();
    assert_eq!(submit(&rig, 3), SubmitOutcome::Rejected(SubmitRejection::Busy));
    assert_eq!(rig.recorder.begin_calls(), 1);
    assert!(
        !rig.service.worker.has_job_in_flight(),
        "отказ не оставил заявку висеть"
    );
}

#[test]
fn second_press_before_the_recorder_even_started_is_busy_because_the_first_request_holds_the_worker() {
    let rig = rig();
    /// Отпускает `begin` при любом выходе из теста (в том числе по провалу), иначе остановка рабочего зависла бы.
    struct ReleaseOnDrop(Arc<FakeRecorder>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release_begin();
        }
    }
    let _release = ReleaseOnDrop(Arc::clone(&rig.recorder));
    // Рекордер ещё «ждёт первый кадр»: статус остаётся свободным, но заявка уже принята.
    rig.recorder.hold_begin();
    assert_eq!(submit(&rig, 1), SubmitOutcome::Accepted);
    rig.recorder.wait_for_begin_calls(1);
    assert_eq!(
        submit(&rig, 2),
        SubmitOutcome::Rejected(SubmitRejection::Busy),
        "два быстрых нажатия не должны начать две серии"
    );
}

#[test]
fn every_series_outcome_maps_to_the_right_screen_outcome() {
    let cases = [
        (SeriesOutcome::Completed, CaptureOutcome::Saved),
        (SeriesOutcome::CompletedWithSkips, CaptureOutcome::Saved),
        (
            SeriesOutcome::OutOfSpace,
            CaptureOutcome::Failed(CaptureFailureReason::Storage),
        ),
        (
            SeriesOutcome::WriteFailed {
                message: "x".to_owned(),
            },
            CaptureOutcome::Failed(CaptureFailureReason::Storage),
        ),
        (
            SeriesOutcome::CameraInterrupted {
                cause: InterruptionCause::CameraSwitched,
            },
            CaptureOutcome::Failed(CaptureFailureReason::Camera),
        ),
        (
            SeriesOutcome::Cancelled,
            CaptureOutcome::Failed(CaptureFailureReason::Processing),
        ),
    ];
    for (outcome, expected) in cases {
        let end = SeriesEnd::Closed(Box::new(last_series("s", outcome.clone(), 5, 0)));
        assert_eq!(outcome_of_end(&end), expected, "{outcome:?}");
    }
    assert_eq!(
        outcome_of_end(&SeriesEnd::ResultMissing {
            series_id: raw_series::SeriesId("s".to_owned())
        }),
        CaptureOutcome::Failed(CaptureFailureReason::Processing)
    );
}

#[test]
fn accepted_counter_counts_requests_the_worker_took_even_when_the_series_is_refused() {
    let rig = rig();
    let counter = rig.service.accepted_counter();
    rig.recorder.will_answer(BeginOutcome::Busy);
    assert_eq!(submit(&rig, 1), SubmitOutcome::Accepted);
    wait_idle_worker(&rig);
    assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(submit(&rig, 2), SubmitOutcome::Accepted);
    assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[test]
fn rec_backend_reports_raw_series_mode_and_substitutes_a_fake_for_scenarios_that_press_the_shutter() {
    use crate::camera_screen_config::CameraScreenConfig;
    use crate::camera_screen_service::SilentShutterSound;
    use crate::capture_backend::{CaptureBackend, CaptureMode, FakeSubstitution, RealBackendParts};

    let rig = rig();
    let mut backend = CaptureBackend::real(RealBackendParts {
        service: Arc::new(rig.service) as _,
        completion_slot: Arc::new(CaptureCompletionSlot::default()),
        shutter_sound: Arc::new(SilentShutterSound::default()),
        monitor: Arc::new(RawSeriesMonitor::new(Arc::new(std::sync::atomic::AtomicU64::new(3)))),
    });
    assert_eq!(backend.diagnostics().mode, CaptureMode::RawSeries);
    assert_eq!(backend.accepted_total(), 3);
    // Сценарий `screen` жмёт затвор ради проверки экрана: серию он писать не должен, ему ставится фейк.
    let config = CameraScreenConfig::default();
    assert_eq!(
        backend.substitute_fake_for_scenario("screen", &config),
        FakeSubstitution::Substituted
    );
    assert!(matches!(
        backend.diagnostics().mode,
        CaptureMode::FakeForScenario { scenario: "screen" }
    ));
    assert!(backend.restore_after_scenario());
    assert_eq!(backend.diagnostics().mode, CaptureMode::RawSeries);
}
