//! Причина немонотонной метки у кормления кодера (sim-04d, пункты 3 и 5): `Flip` — только когда сторона камеры
//! сменилась; тап на холодный объектив той же стороны и тёплый обмен камер той же стороны — `LensSwitch`, даже если
//! заполнитель перехода уже занял слоты сетки.

use super::*;

const PERIOD_60: i64 = 16_666_666;
const BASE: i64 = 1_000_000_000;

fn frame(ts: i64, facing: LensFacing, stream: u64) -> FeedFrame {
    FeedFrame {
        sensor_ts_ns: ts,
        facing,
        stream,
    }
}

/// Пишет живые кадры задней камеры `0..=last_index`; возвращает метку последнего.
fn record_back_frames(feed: &mut EncoderFeed, last_index: i64) -> i64 {
    for index in 0..=last_index {
        let live = frame(BASE + index * PERIOD_60, LensFacing::Back, 1);
        let FeedDecision::Write(plan) = feed.plan(live) else {
            panic!("живой кадр {index} планируется");
        };
        feed.commit(
            Some(live),
            EncoderCopy::Primary,
            plan.primary_pts_ns,
            CopyOutcome::Queued,
            live.sensor_ts_ns,
        );
    }
    BASE + last_index * PERIOD_60
}

/// Поток ушёл, заполнитель перехода занял слоты сетки на 300 мс вперёд; возвращает метку первого слота.
fn fill_the_gap_with_the_filler(feed: &mut EncoderFeed, last_live: i64) -> i64 {
    feed.note_stream_inactive(last_live);
    let now = last_live + 300_000_000;
    let slots = feed.due_filler(now);
    assert!(!slots.is_empty(), "заполнитель занял слоты");
    for slot in &slots {
        feed.commit(
            None,
            EncoderCopy::TransitionFiller,
            slot.pts_ns,
            CopyOutcome::Queued,
            now,
        );
    }
    slots[0].pts_ns
}

#[test]
fn a_tap_on_a_cold_lens_of_the_same_facing_inside_the_filler_gap_is_a_lens_switch_not_a_flip() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_back_frames(&mut feed, 3);
    let first_slot = fill_the_gap_with_the_filler(&mut feed, last_live);
    // Новая задняя камера (другой поток) дала кадр с меткой внутри занятого заполнителем отрезка.
    let colliding = frame(first_slot, LensFacing::Back, 2);
    assert_eq!(
        feed.plan(colliding),
        FeedDecision::NonMonotonic(NonMonotonicCause::LensSwitch)
    );
    let counters = feed.counters().non_monotonic;
    assert_eq!(
        (counters.lens_switch, counters.flip),
        (1, 0),
        "считается как смена объектива, не как переворот"
    );
}

#[test]
fn a_flip_to_the_other_facing_inside_the_filler_gap_stays_a_flip() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_back_frames(&mut feed, 3);
    let first_slot = fill_the_gap_with_the_filler(&mut feed, last_live);
    let colliding = frame(first_slot, LensFacing::Front, 2);
    assert_eq!(
        feed.plan(colliding),
        FeedDecision::NonMonotonic(NonMonotonicCause::Flip)
    );
    let counters = feed.counters().non_monotonic;
    assert_eq!((counters.lens_switch, counters.flip), (0, 1));
}

#[test]
fn a_warm_swap_frame_with_an_earlier_mark_than_the_last_one_is_a_lens_switch_and_changes_nothing() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_back_frames(&mut feed, 3);
    // Первый кадр новой камеры той же стороны: метка на 5 мс раньше последнего кадра старой.
    let earlier = frame(last_live - 5_000_000, LensFacing::Back, 2);
    assert_eq!(
        feed.plan(earlier),
        FeedDecision::NonMonotonic(NonMonotonicCause::LensSwitch)
    );
    assert_eq!(
        feed.counters().non_monotonic.lens_switch,
        1,
        "счётчик записи: кадр отброшен как немонотонный"
    );
    // Состояние монотонности не сдвинуто: следующий кадр новой камеры, уже в порядке, пишется своей меткой.
    let in_order = frame(last_live + PERIOD_60, LensFacing::Back, 2);
    let FeedDecision::Write(plan) = feed.plan(in_order) else {
        panic!("кадр в порядке после отброшенного пишется");
    };
    assert_eq!(plan.primary_pts_ns, in_order.sensor_ts_ns);
}

#[test]
fn an_earlier_mark_of_the_other_facing_is_a_flip() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_back_frames(&mut feed, 3);
    let earlier = frame(last_live - 5_000_000, LensFacing::Front, 2);
    assert_eq!(feed.plan(earlier), FeedDecision::NonMonotonic(NonMonotonicCause::Flip));
}
