//! Хвост стопа и заполнитель в правилах кормления кодера (sim-04d, пункты 9б и 12): метки, которые получит файл.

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

/// Записывает живые кадры `0..=last_index` так, как их пишет шаг видео (часы рендера = метка сенсора); возвращает
/// метку последнего.
fn record_live_frames(feed: &mut EncoderFeed, last_index: i64) -> i64 {
    for index in 0..=last_index {
        let frame = back(BASE + index * PERIOD_60);
        let FeedDecision::Write(plan) = feed.plan(frame) else {
            panic!("живой кадр {index} планируется");
        };
        feed.commit(
            Some(frame),
            EncoderCopy::Primary,
            plan.primary_pts_ns,
            CopyOutcome::Queued,
            frame.sensor_ts_ns,
        );
    }
    BASE + last_index * PERIOD_60
}

/// Ставит слоты заполнителя в файл (как это делает шаг заполнителя) и отдаёт их метки.
fn write_filler(feed: &mut EncoderFeed, slots: &[FillerSlot], now: i64) -> Vec<i64> {
    for slot in slots {
        feed.commit(
            None,
            EncoderCopy::TransitionFiller,
            slot.pts_ns,
            CopyOutcome::Queued,
            now,
        );
    }
    slots.iter().map(|slot| slot.pts_ns).collect()
}

#[test]
fn the_filler_after_a_pause_does_not_run_ahead_by_the_length_of_the_pause() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_live_frames(&mut feed, 3);
    feed.note_stream_inactive(last_live);
    // Во время зазора камеры владелец ставит запись на паузу и снимает с неё: пауза 60 периодов выпадает из файла.
    let pause_length = 60 * PERIOD_60;
    feed.pause(RecordBoundary::from_nanos(last_live + 4 * PERIOD_60))
        .expect("pause");
    feed.resume(
        RecordBoundary::from_nanos(last_live + 4 * PERIOD_60 + pause_length),
        PausedOffset::from_nanos(pause_length),
    )
    .expect("resume");
    // Прошло 100 периодов часов рендера, из них 60 — пауза: на шкале файла прошло 40 периодов.
    let now = last_live + 100 * PERIOD_60;
    let slots = feed.due_filler(now);
    assert!(!slots.is_empty(), "после паузы заполнитель продолжает");
    let newest = slots.last().expect("слоты есть").pts_ns;
    assert!(
        newest <= last_live + 38 * PERIOD_60,
        "слот на шкале файла не дальше 40 периодов за вычетом запаса в два: {} периодов",
        (newest - last_live) / PERIOD_60
    );
}

#[test]
fn a_long_pause_inside_the_camera_gap_is_not_taken_for_a_hung_camera() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_live_frames(&mut feed, 3);
    feed.note_stream_inactive(last_live);
    // Пауза 3 с посреди зазора камеры: дольше предохранителя заполнителя (2 с), но камера при этом не висела.
    let paused_at = last_live + 4 * PERIOD_60;
    let pause_length = 3_000_000_000;
    feed.pause(RecordBoundary::from_nanos(paused_at)).expect("pause");
    let resumed_at = paused_at + pause_length;
    feed.resume(
        RecordBoundary::from_nanos(resumed_at),
        PausedOffset::from_nanos(pause_length),
    )
    .expect("resume");
    // Через 6 периодов после снятия паузы: на шкале файла с ухода потока прошло 10 периодов.
    let now = resumed_at + 6 * PERIOD_60;
    let slots = feed.due_filler(now);
    assert_eq!(
        slots.last().map(|slot| slot.pts_ns),
        Some(last_live + 8 * PERIOD_60),
        "слоты до «сейчас» файла без запаса в два периода: {slots:?}"
    );
    // Сама камера после снятия паузы молчит дольше 2 с записи: вот теперь предохранитель обязан сработать.
    assert!(
        feed.due_filler(resumed_at + 2_100_000_000).is_empty(),
        "зависшей камере слоты не пишутся"
    );
}

#[test]
fn a_stream_that_leaves_during_a_pause_opens_the_filler_only_when_the_pause_ends() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_live_frames(&mut feed, 3);
    let paused_at = last_live + PERIOD_60;
    let pause_length = 3_000_000_000;
    feed.pause(RecordBoundary::from_nanos(paused_at)).expect("pause");
    feed.note_stream_inactive(paused_at + 1_000_000);
    feed.open_filler_after_pause(paused_at + 1_000_000_000);
    assert!(!feed.filler_open(), "на паузе файл стоит, дописывать нечего");
    let resumed_at = paused_at + pause_length;
    feed.resume(
        RecordBoundary::from_nanos(resumed_at),
        PausedOffset::from_nanos(pause_length),
    )
    .expect("resume");
    feed.open_filler_after_pause(resumed_at);
    assert!(feed.filler_open(), "пауза снята, камеры всё ещё нет");
    assert!(feed.filler_awaits_first_live_frame());
    // Через 8 периодов после снятия паузы на шкале файла прошло 9 периодов от последнего кадра, запас — два.
    let slots = feed.due_filler(resumed_at + 8 * PERIOD_60);
    assert_eq!(
        slots.last().map(|slot| slot.pts_ns),
        Some(last_live + 7 * PERIOD_60),
        "{slots:?}"
    );
    // Предохранитель отсчитывает от снятия паузы: до него камеру никто не ждал.
    assert!(!feed.due_filler(resumed_at + 1_900_000_000).is_empty());
    assert!(feed.due_filler(resumed_at + 2_100_000_000).is_empty());
}

#[test]
fn a_pause_without_a_lost_stream_does_not_open_the_filler() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_live_frames(&mut feed, 3);
    let paused_at = last_live + PERIOD_60;
    feed.pause(RecordBoundary::from_nanos(paused_at)).expect("pause");
    feed.resume(
        RecordBoundary::from_nanos(paused_at + PERIOD_60),
        PausedOffset::from_nanos(PERIOD_60),
    )
    .expect("resume");
    feed.open_filler_after_pause(paused_at + 2 * PERIOD_60);
    assert!(
        !feed.filler_open(),
        "камера никуда не уходила: размытых кадров быть не должно"
    );
}

#[test]
fn a_filler_slot_is_never_later_than_the_accepted_stop_boundary() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_live_frames(&mut feed, 3);
    feed.note_stream_inactive(last_live);
    let boundary = last_live + 5 * PERIOD_60;
    feed.request_stop(RecordBoundary::from_nanos(boundary), last_live);
    // Прошло 300 мс: без границы заполнитель ушёл бы на ~16 слотов вперёд.
    let now = last_live + 300_000_000;
    let slots = feed.due_filler(now);
    assert_eq!(
        slots.len(),
        5,
        "слоты с метками от последнего кадра до границы, не дальше"
    );
    assert!(slots.iter().all(|slot| slot.pts_ns <= boundary), "{slots:?}");
    assert_eq!(slots.last().expect("слоты есть").pts_ns, boundary);
}

#[test]
fn a_stop_that_arrives_while_the_stream_is_gone_is_written_to_the_boundary_and_closed_without_a_timeout() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_live_frames(&mut feed, 3);
    feed.note_stream_inactive(last_live);
    // Стоп посреди переворота: до границы 5 периодов, и кадров новой камеры не будет.
    let boundary = last_live + 5 * PERIOD_60;
    let now = last_live + 2 * PERIOD_60;
    feed.request_stop(RecordBoundary::from_nanos(boundary), now);
    assert!(!feed.is_finished(), "хвост не дописан");
    // Обычный заполнитель держит запас в два периода и до границы ещё не дошёл, а заполнитель ушедшего потока — без запаса.
    let slots = feed.due_filler_for_gone_stream(now);
    let written = write_filler(&mut feed, &slots, now);
    assert_eq!(
        written.last().copied(),
        Some(boundary),
        "последний слот файла — граница стопа"
    );
    assert!(written.iter().all(|pts| *pts <= boundary));
    assert!(feed.close_stop_for_gone_stream(), "стоп закрыт именно сейчас");
    assert!(feed.is_finished());
    assert!(
        !feed.stop_tail_timed_out(now + 10_000_000_000),
        "срока хвоста уже нет: он не срабатывает"
    );
    assert_eq!(
        feed.counters().stop_tail_timeouts,
        0,
        "нормальный стоп не считается зависшим хвостом"
    );
    assert!(!feed.close_stop_for_gone_stream(), "закрыть дважды нельзя");
    assert!(
        feed.due_filler_for_gone_stream(now + 1_000_000_000).is_empty(),
        "закрытый файл новых слотов не получает"
    );
}

#[test]
fn a_gone_stream_without_a_stop_or_in_a_pause_writes_nothing_and_closes_nothing() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_live = record_live_frames(&mut feed, 3);
    feed.note_stream_inactive(last_live);
    let now = last_live + 300_000_000;
    assert!(
        feed.due_filler_for_gone_stream(now).is_empty(),
        "без стопа ждать нечего закрывать"
    );
    assert!(!feed.close_stop_for_gone_stream(), "стопа не было — закрывать нечего");
    assert!(!feed.is_finished());
    // Стоп в паузе: граница в окне паузы, слотов нет, но закрыть можно.
    feed.pause(RecordBoundary::from_nanos(last_live + PERIOD_60))
        .expect("pause");
    feed.request_stop(RecordBoundary::from_nanos(last_live + 2 * PERIOD_60), now);
    assert!(feed.due_filler_for_gone_stream(now).is_empty());
    assert!(feed.close_stop_for_gone_stream());
}

#[test]
fn the_tail_deadline_is_the_base_plus_the_look_ahead_delay_and_never_shorter_than_the_base() {
    let base = STOP_TAIL_STALL;
    let long = base + Duration::from_millis(133);
    let mut feed = EncoderFeed::new(VideoFps::Fps30, RecordBoundary::from_nanos(BASE)).with_stop_tail_limit(long);
    assert_eq!(feed.stop_tail_limit(), long);
    feed.request_stop(RecordBoundary::from_nanos(BASE + 1_000_000_000), BASE);
    let at_base = BASE + i64::try_from(base.as_nanos()).expect("срок");
    assert!(
        !feed.stop_tail_timed_out(at_base),
        "базового срока для режима с окном мало"
    );
    assert!(
        !feed.stop_tail_timed_out(at_base + 132_000_000),
        "до удлинённого срока ещё ждём"
    );
    assert!(feed.stop_tail_timed_out(at_base + 133_000_000), "удлинённый срок вышел");
    // Срок короче базового не принимается.
    let clamped = EncoderFeed::new(VideoFps::Fps30, RecordBoundary::from_nanos(BASE))
        .with_stop_tail_limit(Duration::from_millis(1));
    assert_eq!(clamped.stop_tail_limit(), base);
}
