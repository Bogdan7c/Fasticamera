//! Правила кормления кодера: каждый тест проверяет метки и решения, которые получит файл.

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

/// Пишет копии плана как поставленные в порядке файла: сначала дубль предыдущего кадра (если слот свободен), затем
/// сам кадр; возвращает записанные метки.
fn write_all(feed: &mut EncoderFeed, frame: FeedFrame) -> Vec<i64> {
    match feed.plan(frame) {
        FeedDecision::Write(plan) => {
            let mut written = Vec::new();
            if let Some(duplicate) = plan.owed_duplicate_pts_ns {
                feed.commit(None, EncoderCopy::FrontDuplicate, duplicate, CopyOutcome::Queued, 0);
                written.push(duplicate);
            }
            feed.commit(
                Some(frame),
                EncoderCopy::Primary,
                plan.primary_pts_ns,
                CopyOutcome::Queued,
                0,
            );
            written.push(plan.primary_pts_ns);
            written
        }
        FeedDecision::Skip(_) | FeedDecision::NonMonotonic(_) => Vec::new(),
    }
}

#[test]
fn every_back_frame_becomes_one_encoder_frame_with_sensor_pts() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let mut written = Vec::new();
    for index in 0..120 {
        written.extend(write_all(&mut feed, back(BASE + index * PERIOD_60)));
    }
    let expected: Vec<i64> = (0..120).map(|index| BASE + index * PERIOD_60).collect();
    assert_eq!(written, expected);
    assert_eq!(feed.counters().front_doubled_frames, 0);
}

#[test]
fn frames_before_start_boundary_are_skipped() {
    let mut feed = EncoderFeed::new(VideoFps::Fps30, RecordBoundary::from_nanos(BASE));
    assert_eq!(feed.plan(back(BASE - 1)), FeedDecision::Skip(FeedSkip::BeforeStart));
    assert!(matches!(feed.plan(back(BASE)), FeedDecision::Write(plan) if plan.primary_pts_ns == BASE));
}

#[test]
fn front_30_in_60_file_writes_each_frame_twice_with_exact_period() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let front_period = 2 * PERIOD_60;
    let mut written = Vec::new();
    for index in 0..10 {
        written.extend(write_all(&mut feed, front(BASE + index * front_period)));
    }
    // Дубль пишется перед следующим живым кадром: у последнего кадра следующего нет, его дубль считается.
    assert_eq!(written.len(), 19);
    for pair in written[..18].chunks(2) {
        assert_eq!(
            pair[1] - pair[0],
            feed.period_ns(),
            "дубль ровно через период после своего кадра"
        );
    }
    assert!(written.windows(2).all(|step| step[1] > step[0]));
    assert_eq!(feed.counters().front_doubled_frames, 9);
    feed.finish();
    let counters = feed.counters();
    assert_eq!(
        (counters.front_duplicate_unwritten, counters.front_duplicate_collided),
        (1, 0)
    );
}

#[test]
fn front_at_full_file_rate_never_loses_a_live_frame_to_a_duplicate() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    assert_eq!(
        write_all(&mut feed, front(BASE)),
        vec![BASE],
        "первый кадр: частота неизвестна, дубль только запомнен до следующего кадра"
    );
    assert!(feed.duplicates.is_pending());
    // Камера на 60: следующий живой кадр ровно на слоте дубля. Слот отдан живому кадру: кадр записан (а не отброшен
    // охраной монотонности), дубль считается.
    assert_eq!(write_all(&mut feed, front(BASE + PERIOD_60)), vec![BASE + PERIOD_60]);
    assert_eq!(feed.counters().non_monotonic.total(), 0, "живой кадр не потерян");
    assert_eq!(feed.counters().front_duplicate_collided, 1);
    // Дальше камера идёт на полной частоте: дубль не планируется вовсе.
    assert_eq!(
        write_all(&mut feed, front(BASE + 2 * PERIOD_60)),
        vec![BASE + 2 * PERIOD_60]
    );
    assert!(!feed.duplicates.is_pending());
    assert_eq!(feed.counters().front_doubled_frames, 0);
}

#[test]
fn hal_burst_after_a_slow_frame_drops_the_duplicate_not_the_live_frame() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    // Медленный кадр (30 к/с): дубль планируется. Следующий кадр приходит всплеском на 5 мс позже — раньше слота
    // дубля (период 16,7 мс): слот отдан живому кадру.
    assert_eq!(write_all(&mut feed, front(BASE)), vec![BASE]);
    let burst = BASE + 5_000_000;
    assert_eq!(write_all(&mut feed, front(burst)), vec![burst]);
    let counters = feed.counters();
    assert_eq!(counters.non_monotonic.total(), 0);
    assert_eq!(
        (counters.front_duplicate_collided, counters.front_doubled_frames),
        (1, 0)
    );
    // Следующий кадр снова с интервалом больше полутора периодов: его дубль запомнен и пишется строго между ним и
    // кадром после него.
    let next = burst + 3 * PERIOD_60;
    assert_eq!(write_all(&mut feed, front(next)), vec![next]);
    let after = next + 3 * PERIOD_60;
    assert_eq!(write_all(&mut feed, front(after)), vec![next + PERIOD_60, after]);
    assert_eq!(feed.counters().front_doubled_frames, 1);
}

#[test]
fn pending_duplicate_is_counted_when_its_next_frame_never_comes() {
    // Переворот: следующего кадра этой камеры не будет, слот займёт заполнитель.
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_all(&mut feed, front(BASE));
    feed.note_stream_inactive(BASE);
    assert_eq!(feed.counters().front_duplicate_unwritten, 1);
    // Окно паузы: следующий кадр не пишется.
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_all(&mut feed, front(BASE));
    feed.pause(RecordBoundary::from_nanos(BASE + PERIOD_60)).expect("pause");
    assert!(write_all(&mut feed, front(BASE + 2 * PERIOD_60)).is_empty());
    assert_eq!(feed.counters().front_duplicate_unwritten, 1);
    // Стоп: граница записана — дубль без следующего кадра считается.
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_all(&mut feed, front(BASE));
    feed.request_stop(RecordBoundary::from_nanos(BASE + 4 * PERIOD_60), 0);
    write_all(&mut feed, front(BASE + 4 * PERIOD_60));
    assert!(feed.is_finished());
    assert_eq!(
        feed.counters().front_duplicate_unwritten,
        1,
        "дубль последнего кадра не потерян молча"
    );
}

#[test]
fn front_in_30_file_is_never_doubled() {
    let mut feed = EncoderFeed::new(VideoFps::Fps30, RecordBoundary::from_nanos(BASE));
    assert_eq!(write_all(&mut feed, front(BASE)).len(), 1);
}

/// Выдаёт план записи кадра и сообщает, обещан ли ему дубль (то, по чему шаг заказывает полный кадр цепочки).
fn owes_duplicate_after_plan(feed: &mut EncoderFeed, frame: FeedFrame) -> bool {
    assert!(
        matches!(feed.plan(frame), FeedDecision::Write(_)),
        "кадр должен быть записан"
    );
    feed.owes_front_duplicate_of_current_frame()
}

#[test]
fn only_a_front_frame_in_a_50_60_file_owes_a_duplicate_so_only_its_step_needs_the_full_frame() {
    let mut front_60 = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    assert!(
        owes_duplicate_after_plan(&mut front_60, front(BASE)),
        "фронталка 30 в файле 60: дубль"
    );
    let mut back_60 = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    assert!(
        !owes_duplicate_after_plan(&mut back_60, back(BASE)),
        "задняя камера не дублируется"
    );
    let mut front_30 = EncoderFeed::new(VideoFps::Fps30, RecordBoundary::from_nanos(BASE));
    assert!(
        !owes_duplicate_after_plan(&mut front_30, front(BASE)),
        "файл 30: дубля нет"
    );
    // Фронталка на полной частоте файла: дубль не нужен, и шаг не платит переносом.
    let mut full_rate = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_all(&mut full_rate, front(BASE));
    assert!(
        !owes_duplicate_after_plan(&mut full_rate, front(BASE + PERIOD_60)),
        "интервал равен периоду файла: дубль не нужен"
    );
}

#[test]
fn pause_window_is_excluded_and_resumed_pts_continue_without_gap() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let pause_at = BASE + 10 * PERIOD_60;
    let resume_at = BASE + 70 * PERIOD_60;
    let offset = resume_at - pause_at;
    feed.pause(RecordBoundary::from_nanos(pause_at)).expect("pause");
    feed.resume(RecordBoundary::from_nanos(resume_at), PausedOffset::from_nanos(offset))
        .expect("resume");
    let mut written = Vec::new();
    for index in 0..100 {
        written.extend(write_all(&mut feed, back(BASE + index * PERIOD_60)));
    }
    assert_eq!(written.len(), 40, "10 before pause + 30 after resume");
    assert_eq!(feed.counters().paused_window_frames, 60);
    // Возобновлённые метки продолжают ровно через период после последней до паузы.
    assert_eq!(written[10] - written[9], PERIOD_60);
    assert!(written.windows(2).all(|step| step[1] - step[0] == PERIOD_60));
}

#[test]
fn frames_before_pause_still_in_look_ahead_keep_old_offset() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    feed.pause(RecordBoundary::from_nanos(BASE + 5 * PERIOD_60))
        .expect("pause");
    // Команда паузы пришла раньше, чем из look-ahead вышли кадры до неё: они записываются.
    assert_eq!(
        write_all(&mut feed, back(BASE + 4 * PERIOD_60)),
        vec![BASE + 4 * PERIOD_60]
    );
    assert_eq!(
        feed.plan(back(BASE + 5 * PERIOD_60)),
        FeedDecision::Skip(FeedSkip::PausedWindow)
    );
}

#[test]
fn pause_commands_validate_state_and_offset() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    assert_eq!(
        feed.resume(RecordBoundary::from_nanos(BASE), PausedOffset::ZERO),
        Err(PauseCommandError::NotPaused)
    );
    feed.pause(RecordBoundary::from_nanos(BASE + 100)).expect("pause");
    assert_eq!(
        feed.pause(RecordBoundary::from_nanos(BASE + 200)),
        Err(PauseCommandError::AlreadyPaused)
    );
    feed.resume(RecordBoundary::from_nanos(BASE + 900), PausedOffset::from_nanos(800))
        .expect("resume");
    feed.pause(RecordBoundary::from_nanos(BASE + 1_000))
        .expect("second pause");
    assert!(matches!(
        feed.resume(RecordBoundary::from_nanos(BASE + 2_000), PausedOffset::from_nanos(10)),
        Err(PauseCommandError::OffsetShrinks { .. })
    ));
    assert_eq!(feed.latest_offset(), PausedOffset::from_nanos(800));
}

#[test]
fn stop_writes_natural_tail_up_to_boundary_frame_then_closes() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    for index in 0..5 {
        write_all(&mut feed, back(BASE + index * PERIOD_60));
    }
    let ends_at = BASE + 7 * PERIOD_60;
    feed.request_stop(RecordBoundary::from_nanos(ends_at), 0);
    assert!(feed.is_stopping() && !feed.is_finished());
    // Хвост look-ahead: кадры 5, 6 и кадр границы 7 пишутся.
    for index in 5..=7 {
        assert_eq!(write_all(&mut feed, back(BASE + index * PERIOD_60)).len(), 1);
    }
    assert!(feed.is_finished());
    assert_eq!(
        feed.plan(back(BASE + 8 * PERIOD_60)),
        FeedDecision::Skip(FeedSkip::AfterStop)
    );
}

#[test]
fn stalled_stop_tail_times_out_once() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    feed.request_stop(RecordBoundary::from_nanos(BASE + 10 * PERIOD_60), 1_000);
    let stall = i64::try_from(STOP_TAIL_STALL.as_nanos()).expect("stall");
    assert!(!feed.stop_tail_timed_out(1_000 + stall - 1));
    assert!(feed.stop_tail_timed_out(1_000 + stall));
    assert!(!feed.stop_tail_timed_out(1_000 + 2 * stall));
    assert!(feed.is_finished());
    assert_eq!(feed.counters().stop_tail_timeouts, 1);
}

#[test]
fn busy_counts_only_that_copy_and_does_not_advance_pts() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_all(&mut feed, front(BASE));
    let next = BASE + 3 * PERIOD_60;
    let FeedDecision::Write(plan) = feed.plan(front(next)) else {
        panic!("следующий кадр фронтальной камеры должен писаться");
    };
    feed.commit(
        None,
        EncoderCopy::FrontDuplicate,
        plan.owed_duplicate_pts_ns.expect("duplicate"),
        CopyOutcome::Busy,
        0,
    );
    feed.commit(
        Some(front(next)),
        EncoderCopy::Primary,
        plan.primary_pts_ns,
        CopyOutcome::Busy,
        0,
    );
    let counters = feed.counters();
    assert_eq!((counters.encoder_busy, counters.encoder_busy_duplicate), (1, 1));
    // Монотонность не сдвинута: следующий кадр с той же меткой ещё можно записать.
    assert!(matches!(feed.plan(front(next)), FeedDecision::Write(_)));
}

#[test]
fn hidden_frame_filler_takes_the_slot_of_the_frame_and_closes_the_stop_boundary() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_all(&mut feed, back(BASE));
    let boundary = BASE + 2 * PERIOD_60;
    feed.request_stop(RecordBoundary::from_nanos(boundary), 0);
    // Кадр границы экран прячет (переворот, холодный баланс белого): в файл идёт заполнитель на его метку.
    let hidden = back(boundary);
    let FeedDecision::Write(plan) = feed.plan(hidden) else {
        panic!("скрытый кадр планируется как обычный");
    };
    feed.commit(
        Some(hidden),
        EncoderCopy::HiddenFrameFiller,
        plan.primary_pts_ns,
        CopyOutcome::Queued,
        0,
    );
    assert!(feed.is_finished(), "заполнитель на метке границы закрывает файл");
    assert_eq!(feed.counters().hidden_frame_fillers, 1);
    assert_eq!(feed.start_report().first_frame_sensor_ts_ns, Some(BASE));
    // Метка занята: следующий выход с этой меткой не пишется.
    assert_eq!(feed.plan(back(boundary)), FeedDecision::Skip(FeedSkip::AfterStop));
}

#[test]
fn hidden_frame_without_a_picture_to_fill_is_counted_and_does_not_close_the_file() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    feed.request_stop(RecordBoundary::from_nanos(BASE + PERIOD_60), 0);
    let FeedDecision::Write(_) = feed.plan(back(BASE + PERIOD_60)) else {
        panic!("кадр границы планируется");
    };
    feed.note_hidden_frame_unfilled();
    assert_eq!(feed.counters().hidden_frames_unfilled, 1);
    assert_eq!(feed.counters().hidden_frame_fillers, 0);
    assert!(
        !feed.is_finished(),
        "кадр не дошёл до кодера — хвост дописывает следующий выход"
    );
}

#[test]
fn flip_filler_fills_gap_and_first_new_camera_frame_after_filler_is_guarded() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let last_back = BASE + 3 * PERIOD_60;
    for index in 0..=3 {
        let frame = back(BASE + index * PERIOD_60);
        if let FeedDecision::Write(plan) = feed.plan(frame) {
            // Живой кадр записан в момент рендера = своя метка (часы рендера идут вместе с сенсором).
            feed.commit(
                Some(frame),
                EncoderCopy::Primary,
                plan.primary_pts_ns,
                CopyOutcome::Queued,
                frame.sensor_ts_ns,
            );
        }
    }
    feed.note_stream_inactive(last_back);
    // Через 300 мс без кадров: слоты до «сейчас − 2 периода».
    let now = last_back + 300_000_000;
    let slots = feed.due_filler(now);
    assert!(!slots.is_empty());
    assert_eq!(slots[0].pts_ns, last_back + PERIOD_60);
    for slot in &slots {
        feed.commit(
            None,
            EncoderCopy::TransitionFiller,
            slot.pts_ns,
            CopyOutcome::Queued,
            now,
        );
    }
    assert!(feed.due_filler(now).is_empty(), "all due slots consumed");
    assert_eq!(feed.counters().held_transition_frames, slots.len() as u64);
    // Кадр новой камеры с меткой внутри заполненного отрезка — охрана монотонности, причина «переворот».
    let colliding = front(slots[0].pts_ns);
    assert_eq!(
        feed.plan(colliding),
        FeedDecision::NonMonotonic(NonMonotonicCause::Flip)
    );
    assert_eq!(feed.counters().non_monotonic.flip, 1);
    // Свежий кадр позже заполнителя пишется и закрывает окно заполнителя.
    let fresh = front(now);
    assert_eq!(write_all(&mut feed, fresh).first(), Some(&now));
    assert!(feed.due_filler(now + 300_000_000).is_empty());
}

/// Записывает живой кадр так, как это делает шаг видео (метка файла = метка сенсора).
fn write_live(feed: &mut EncoderFeed, frame: FeedFrame) {
    write_all(feed, frame);
}

#[test]
fn filler_window_survives_first_frame_arrival_and_fills_up_to_its_pts_without_a_hole() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_live(&mut feed, back(BASE));
    feed.note_stream_inactive(BASE);
    assert!(feed.filler_open());
    // Первый кадр новой камеры пришёл (в look-ahead стабилизатора, выхода ещё нет): окно открыто, метка известна.
    let first_front = front(BASE + 10 * PERIOD_60);
    assert!(feed.announce_first_live_frame(first_front), "граница объявлена");
    assert!(
        feed.filler_open(),
        "приход кадра окно не закрывает: файл ещё не получил живого кадра"
    );
    assert!(
        !feed.announce_first_live_frame(front(BASE + 11 * PERIOD_60)),
        "граница объявляется один раз"
    );
    // «Сейчас» почти равно метке кадра: без границы запас в два периода оставил бы дыру перед ним.
    let now = BASE + 10 * PERIOD_60 + 1_000;
    let slots = feed.due_filler(now);
    let pts: Vec<i64> = slots.iter().map(|slot| slot.pts_ns).collect();
    let expected: Vec<i64> = (1..10).map(|index| BASE + index * PERIOD_60).collect();
    assert_eq!(
        pts, expected,
        "слоты сплошняком от последнего живого до кадра новой камеры, строго раньше его метки"
    );
    for slot in &slots {
        feed.commit(
            None,
            EncoderCopy::TransitionFiller,
            slot.pts_ns,
            CopyOutcome::Queued,
            now,
        );
    }
    // Первый живой кадр записан без охраны монотонности и закрывает окно.
    assert_eq!(
        write_all(&mut feed, first_front).first(),
        Some(&(BASE + 10 * PERIOD_60))
    );
    assert!(!feed.filler_open(), "запись живого кадра закрывает окно заполнителя");
    assert_eq!(feed.counters().non_monotonic.flip, 0);
}

#[test]
fn non_monotonic_after_resume_is_attributed_to_resume() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_all(&mut feed, back(BASE + 10 * PERIOD_60));
    feed.pause(RecordBoundary::from_nanos(BASE + 11 * PERIOD_60))
        .expect("pause");
    // Сдвиг больше окна паузы (ошибка источника): метка после возобновления «назад».
    feed.resume(
        RecordBoundary::from_nanos(BASE + 12 * PERIOD_60),
        PausedOffset::from_nanos(5 * PERIOD_60),
    )
    .expect("resume");
    assert_eq!(
        feed.plan(back(BASE + 12 * PERIOD_60)),
        FeedDecision::NonMonotonic(NonMonotonicCause::Resume)
    );
}

#[test]
fn stop_with_boundary_already_written_finishes_immediately() {
    let mut feed = EncoderFeed::new(VideoFps::Fps30, RecordBoundary::from_nanos(BASE));
    write_all(&mut feed, back(BASE));
    write_all(&mut feed, back(BASE + 2 * PERIOD_60));
    feed.request_stop(RecordBoundary::from_nanos(BASE + PERIOD_60), 0);
    assert!(feed.is_finished(), "кадр после границы уже записан: хвост в файле");
    assert_eq!(
        feed.plan(back(BASE + 4 * PERIOD_60)),
        FeedDecision::Skip(FeedSkip::AfterStop)
    );
}

// ---- Стоп во время паузы (finding 2) ----

#[test]
fn stop_requested_while_paused_reaches_boundary_at_first_paused_window_frame_without_tail_timeout() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    for index in 0..10 {
        write_all(&mut feed, back(BASE + index * PERIOD_60));
    }
    let pause_at = BASE + 10 * PERIOD_60;
    feed.pause(RecordBoundary::from_nanos(pause_at)).expect("pause");
    // Приложение останавливает «сейчас» — граница внутри окна паузы.
    feed.request_stop(RecordBoundary::from_nanos(pause_at + 5 * PERIOD_60), 0);
    assert!(
        !feed.is_finished(),
        "кадры до паузы могут ещё сидеть в look-ahead: хвост не закрыт"
    );
    // Выход до паузы (из look-ahead) пишется как обычно и границы не достигает.
    assert_eq!(
        write_all(&mut feed, back(pause_at - 1)).len(),
        1,
        "кадр до паузы дописывается"
    );
    assert!(!feed.is_finished());
    // Первый выход в окне паузы: все кадры до паузы записаны — граница достигнута.
    assert_eq!(
        feed.plan(back(pause_at + PERIOD_60)),
        FeedDecision::Skip(FeedSkip::PausedWindow)
    );
    assert!(feed.is_finished(), "стоп на паузе достиг границы без ожидания хвоста");
    let stall = i64::try_from(STOP_TAIL_STALL.as_nanos()).expect("stall");
    assert!(!feed.stop_tail_timed_out(10 * stall));
    assert_eq!(
        feed.counters().stop_tail_timeouts,
        0,
        "таймаут хвоста не должен срабатывать"
    );
}

#[test]
fn stop_requested_after_a_paused_window_frame_was_seen_finishes_immediately() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    for index in 0..4 {
        write_all(&mut feed, back(BASE + index * PERIOD_60));
    }
    let pause_at = BASE + 4 * PERIOD_60;
    feed.pause(RecordBoundary::from_nanos(pause_at)).expect("pause");
    assert_eq!(
        feed.plan(back(pause_at + 2 * PERIOD_60)),
        FeedDecision::Skip(FeedSkip::PausedWindow)
    );
    feed.request_stop(RecordBoundary::from_nanos(pause_at + 6 * PERIOD_60), 0);
    assert!(
        feed.is_finished(),
        "выход в окне паузы уже был: хвост до паузы в файле целиком"
    );
}

#[test]
fn stop_before_the_pause_boundary_still_waits_for_its_own_tail_frame() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    for index in 0..4 {
        write_all(&mut feed, back(BASE + index * PERIOD_60));
    }
    // Пауза позже границы стопа: окно паузы ничего не закрывает, ждём кадр границы.
    feed.pause(RecordBoundary::from_nanos(BASE + 20 * PERIOD_60))
        .expect("pause");
    feed.request_stop(RecordBoundary::from_nanos(BASE + 6 * PERIOD_60), 0);
    assert!(!feed.is_finished());
    assert_eq!(write_all(&mut feed, back(BASE + 6 * PERIOD_60)).len(), 1);
    assert!(feed.is_finished());
}

// ---- Кадр границы стопа, не дошедший до кодера (finding 9) ----

#[test]
fn boundary_frame_that_never_reaches_the_encoder_does_not_close_the_file_without_its_tail() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    write_all(&mut feed, back(BASE));
    let ends_at = BASE + 2 * PERIOD_60;
    feed.request_stop(RecordBoundary::from_nanos(ends_at), 0);
    // Кадр границы спланирован, но кодер занят: он не записан — файл не закрывается.
    let FeedDecision::Write(plan) = feed.plan(back(ends_at)) else {
        panic!("кадр границы должен получить план записи");
    };
    feed.commit(
        Some(back(ends_at)),
        EncoderCopy::Primary,
        plan.primary_pts_ns,
        CopyOutcome::Busy,
        0,
    );
    assert!(!feed.is_finished(), "кадр границы не записан — хвоста в файле нет");
    // Следующий выход (уже за границей) записывается и закрывает файл.
    assert_eq!(write_all(&mut feed, back(ends_at + PERIOD_60)).len(), 1);
    assert!(feed.is_finished());
}

#[test]
fn boundary_frame_without_encoder_source_is_counted_and_keeps_waiting() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    feed.request_stop(RecordBoundary::from_nanos(BASE + PERIOD_60), 0);
    // План есть, картинки-источника нет (сессия вызывает `note_source_unavailable` и не коммитит).
    assert!(matches!(feed.plan(back(BASE + PERIOD_60)), FeedDecision::Write(_)));
    feed.note_source_unavailable();
    assert_eq!(feed.counters().source_unavailable, 1);
    assert!(!feed.is_finished());
}

// ---- Начало записи позже границы старта (finding 3) ----

#[test]
fn attach_after_outputs_raises_start_boundary_and_reports_first_written_frame() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    // Три выхода с меткой >= границы ушли в превью до подключения кодера.
    feed.note_attached_after_outputs(Some(BASE + 2 * PERIOD_60), 3);
    let report = feed.start_report();
    assert_eq!(report.requested_ns, BASE);
    assert_eq!(report.effective_ns, BASE + 2 * PERIOD_60 + 1);
    assert_eq!(report.gap_frames, 3);
    assert_eq!(report.first_frame_sensor_ts_ns, None);
    // Выход, который кодер мог получить, — первый после подключения.
    write_all(&mut feed, back(BASE + 3 * PERIOD_60));
    assert_eq!(
        feed.start_report().first_frame_sensor_ts_ns,
        Some(BASE + 3 * PERIOD_60),
        "звук выравнивается по метке первого записанного кадра"
    );
}

#[test]
fn attach_with_start_boundary_in_the_future_keeps_requested_boundary_and_counts_early_frames() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE + 10 * PERIOD_60));
    feed.note_attached_after_outputs(Some(BASE), 0);
    assert_eq!(feed.start_report().effective_ns, BASE + 10 * PERIOD_60);
    assert_eq!(
        feed.plan(back(BASE + PERIOD_60)),
        FeedDecision::Skip(FeedSkip::BeforeStart)
    );
    assert_eq!(feed.counters().before_start_frames, 1);
}

// ---- Часы рендера нечитаемы (finding 15) ----

#[test]
fn stop_without_clock_starts_the_tail_timer_at_the_first_readable_clock_instead_of_timing_out_at_once() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let stall = i64::try_from(STOP_TAIL_STALL.as_nanos()).expect("stall");
    feed.request_stop_without_clock(RecordBoundary::from_nanos(BASE + 10 * PERIOD_60));
    // Реальные часы большие (секунды работы устройства): от «нуля» это был бы мгновенный таймаут.
    let clock_now = 5_000_000_000_000;
    assert!(
        !feed.stop_tail_timed_out(clock_now),
        "первый прочитанный момент только запускает отсчёт"
    );
    assert!(!feed.stop_tail_timed_out(clock_now + stall - 1));
    assert!(feed.stop_tail_timed_out(clock_now + stall));
    assert_eq!(feed.counters().stop_tail_timeouts, 1);
}

#[test]
fn abandoned_stop_tail_is_counted_once_and_closes_the_feed() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    assert!(!feed.abandon_stop_tail(), "без стопа бросать нечего");
    assert!(!feed.is_finished(), "без стопа бросать нечего");
    feed.request_stop_without_clock(RecordBoundary::from_nanos(BASE + 10 * PERIOD_60));
    assert!(feed.abandon_stop_tail(), "срок засчитан именно этим вызовом");
    assert!(!feed.abandon_stop_tail(), "повторный вызов ничего не засчитывает");
    assert!(feed.is_finished());
    assert_eq!(feed.counters().stop_tail_timeouts, 1);
}
