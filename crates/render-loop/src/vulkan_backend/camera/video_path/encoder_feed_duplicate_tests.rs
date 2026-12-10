//! Дубль кадра фронтальной камеры у правил кормления: прямой шаг забирает метку дубля и пишет его сам.

use super::*;

const PERIOD_60: i64 = 16_666_666;
const BASE: i64 = 1_000_000_000;

fn back(ts: i64) -> FeedFrame {
    FeedFrame {
        sensor_ts_ns: ts,
        facing: LensFacing::Back,
        stream: 1,
    }
}

fn front(ts: i64) -> FeedFrame {
    FeedFrame {
        sensor_ts_ns: ts,
        facing: LensFacing::Front,
        stream: 2,
    }
}

#[test]
fn a_planned_duplicate_is_taken_once_by_the_step_that_writes_it_and_never_waits_for_the_next_frame() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let FeedDecision::Write(plan) = feed.plan(front(BASE)) else {
        panic!("кадр должен быть записан");
    };
    let duplicate_pts = feed
        .take_planned_duplicate()
        .expect("фронталка в файле 60: дубль обещан");
    assert_eq!(
        duplicate_pts - plan.primary_pts_ns,
        PERIOD_60,
        "дубль стоит ровно на период файла позже кадра"
    );
    assert_eq!(
        feed.take_planned_duplicate(),
        None,
        "обещание снимается при первом взятии"
    );
    assert!(!feed.owes_front_duplicate_of_current_frame());
    feed.commit(
        Some(front(BASE)),
        EncoderCopy::Primary,
        plan.primary_pts_ns,
        CopyOutcome::Queued,
        0,
    );
    let counters = feed.counters();
    assert_eq!(
        (counters.front_duplicate_unwritten, counters.front_duplicate_collided),
        (0, 0)
    );
    feed.commit(None, EncoderCopy::FrontDuplicate, duplicate_pts, CopyOutcome::Queued, 0);
    assert_eq!(feed.counters().front_doubled_frames, 1, "дубль записан тем же шагом");
}

#[test]
fn a_back_camera_frame_has_no_duplicate_to_take() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    assert!(matches!(feed.plan(back(BASE)), FeedDecision::Write(_)));
    assert_eq!(feed.take_planned_duplicate(), None);
}

/// Ставит кадр фронталки и его немедленный дубль (как прямой шаг) и возвращает метку дубля.
fn write_front_with_immediate_duplicate(feed: &mut EncoderFeed, frame: FeedFrame) -> i64 {
    let FeedDecision::Write(plan) = feed.plan(frame) else {
        panic!("кадр {} должен быть записан", frame.sensor_ts_ns);
    };
    let duplicate_pts = feed.take_planned_duplicate().expect("дубль обещан");
    feed.commit(
        Some(frame),
        EncoderCopy::Primary,
        plan.primary_pts_ns,
        CopyOutcome::Queued,
        0,
    );
    feed.commit(None, EncoderCopy::FrontDuplicate, duplicate_pts, CopyOutcome::Queued, 0);
    duplicate_pts
}

#[test]
fn an_even_front_cadence_with_immediate_duplicates_loses_no_live_frame() {
    // Фронталка 30 к/с в файле 60: кадры через два периода, дубль ровно посередине.
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    for index in 0..8 {
        write_front_with_immediate_duplicate(&mut feed, front(BASE + index * 2 * PERIOD_60));
    }
    let counters = feed.counters();
    assert_eq!(counters.front_doubled_frames, 8, "каждый кадр удвоен сразу");
    assert_eq!(counters.non_monotonic.total(), 0, "ни один живой кадр не отброшен");
}

/// Планирует кадр фронталки и решает судьбу его дубля по метке следующего живого кадра в очереди (как прямой шаг).
fn plan_front_and_settle(
    feed: &mut EncoderFeed,
    frame: FeedFrame,
    next_live_ts: Option<i64>,
) -> (WritePlan, DuplicateSettlement) {
    let FeedDecision::Write(plan) = feed.plan(frame) else {
        panic!("кадр {} должен быть записан", frame.sensor_ts_ns);
    };
    let settlement = feed.settle_planned_duplicate(next_live_ts);
    (plan, settlement)
}

#[test]
fn a_duplicate_is_given_to_a_live_frame_already_queued_before_its_slot_and_that_frame_reaches_the_file() {
    // Всплеск после простоя: следующий кадр фронталки уже лежит в очереди раньше слота дубля (`A + период`).
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let early_next = BASE + PERIOD_60 / 2;
    let (plan, settlement) = plan_front_and_settle(&mut feed, front(BASE), Some(early_next));
    assert_eq!(settlement, DuplicateSettlement::GivenToLiveFrame);
    assert_eq!(
        feed.take_planned_duplicate(),
        None,
        "дубль не записывается: слот отдан живому кадру"
    );
    feed.commit(
        Some(front(BASE)),
        EncoderCopy::Primary,
        plan.primary_pts_ns,
        CopyOutcome::Queued,
        0,
    );
    // Живой кадр, которому отдан слот, ложится в файл, а не отбрасывается охраной монотонности.
    let FeedDecision::Write(next_plan) = feed.plan(front(early_next)) else {
        panic!("живой кадр обязан лечь в файл");
    };
    assert_eq!(next_plan.primary_pts_ns, plan.primary_pts_ns + PERIOD_60 / 2);
    let counters = feed.counters();
    assert_eq!(counters.non_monotonic.total(), 0, "ни один живой кадр не потерян");
    assert_eq!(counters.front_duplicate_collided, 1, "отданный дубль посчитан");
    assert_eq!(counters.front_doubled_frames, 0, "дубль в файл не попал");
    assert_eq!(
        counters.front_duplicate_unwritten, 0,
        "это не потеря дубля по концу файла"
    );
}

#[test]
fn a_duplicate_is_kept_when_the_queue_is_empty_or_the_next_live_frame_comes_after_its_slot() {
    for next_live_ts in [None, Some(BASE + 2 * PERIOD_60), Some(BASE + 3 * PERIOD_60)] {
        let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
        let (plan, settlement) = plan_front_and_settle(&mut feed, front(BASE), next_live_ts);
        assert_eq!(settlement, DuplicateSettlement::Kept, "очередь {next_live_ts:?}");
        assert_eq!(feed.take_planned_duplicate(), Some(plan.primary_pts_ns + PERIOD_60));
        assert_eq!(feed.counters().front_duplicate_collided, 0);
    }
}

#[test]
fn a_frame_without_a_promised_duplicate_is_not_touched_by_the_question_about_the_next_live_frame() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let (_, settlement) = plan_front_and_settle(&mut feed, back(BASE), Some(BASE + 1));
    assert_eq!(settlement, DuplicateSettlement::NotOwed);
    assert_eq!(
        feed.counters().front_duplicate_collided,
        0,
        "нечего отдавать — ничего не считается"
    );
}

#[test]
fn without_the_question_a_live_frame_before_the_duplicate_slot_is_dropped_by_the_monotonic_guard() {
    // Оборотная сторона (доказательство, что вопрос нужен): дубль уже стоит в файле на `A + период`, кадр раньше него
    // отбрасывает охрана монотонности.
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let duplicate_pts = write_front_with_immediate_duplicate(&mut feed, front(BASE));
    let early = front(duplicate_pts - PERIOD_60 / 2);
    assert!(matches!(feed.plan(early), FeedDecision::NonMonotonic(_)));
    assert_eq!(feed.counters().non_monotonic.total(), 1);
}
