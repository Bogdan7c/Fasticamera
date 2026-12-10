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

#[test]
fn a_front_frame_arriving_right_after_a_burst_is_dropped_by_the_monotonic_guard_instead_of_the_duplicate() {
    // Цена немедленного дубля (решение владельцу): следующий кадр пришёл раньше слота дубля (всплеск после простоя).
    // Дубль уже стоит в файле на `A + период`, поэтому кадр с меткой раньше него отбрасывает охрана монотонности;
    // старый отложенный дубль в этом случае жертвовал собой (`front_duplicate_collided`).
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let duplicate_pts = write_front_with_immediate_duplicate(&mut feed, front(BASE));
    let early = front(duplicate_pts - PERIOD_60 / 2);
    assert!(
        matches!(feed.plan(early), FeedDecision::NonMonotonic(_)),
        "кадр раньше слота уже записанного дубля не может лечь в файл"
    );
    let counters = feed.counters();
    assert_eq!(
        counters.non_monotonic.total(),
        1,
        "потеря живого кадра посчитана, не молчит"
    );
    assert_eq!(counters.front_duplicate_collided, 0, "дубль не жертвовал собой");
}
