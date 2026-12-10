//! Тесты чистых правил пар `Dual-Cam` ([`super::FrontPairing`]).

use video_contract::VideoFps;

use super::*;

/// Период 30 к/с, нс.
const PERIOD_30: i64 = NS_PER_SEC / 30;
/// Кольцо с запасом под look-ahead 8 кадров.
const RING: usize = 11;
/// Начало шкалы меток.
const T0: i64 = 1_000_000_000;

fn pairing() -> FrontPairing {
    FrontPairing::new(VideoFps::Fps30, RING)
}

/// Пишет кадр фронталки в ячейку, которую выбирают правила, и возвращает её.
fn push_front(pairing: &mut FrontPairing, ts_ns: i64) -> FrontSlot {
    let slot = pairing.slot_for_next_front().expect("свободная ячейка");
    pairing.note_front_output(slot, ts_ns);
    slot
}

/// Кадры очереди ведения идут в файл и ставятся в кодер успешно (как при нормальной записи).
fn lead_to_file(pairing: &mut FrontPairing, max_frames: usize) -> Vec<LeadFrame> {
    let frames = pairing.take_lead_frames(max_frames, LeadDestination::File);
    for frame in &frames {
        pairing.note_lead_written(*frame);
    }
    frames
}

/// Сверка: каждый кадр фронталки учтён ровно один раз.
fn assert_fronts_accounted(pairing: &FrontPairing, fronts_pushed: u64) {
    let counters = pairing.counters();
    assert_eq!(
        counters.pairs
            + counters.front_master_frames
            + counters.lead_frames_unwritten
            + counters.front_skipped
            + pairing.awaiting(),
        fronts_pushed,
        "{counters:?}"
    );
}

#[test]
fn constant_phase_lead_pairs_every_rear_with_its_own_front_once() {
    let mut pairing = pairing();
    // Фронталка опережает заднюю на 9 мс (меньше полупериода 16,7 мс): каждая задняя — своя пара.
    let offset = 9_000_000;
    let mut used = Vec::new();
    for index in 0..60 {
        let rear_ts = T0 + index * PERIOD_30;
        let front_slot = push_front(&mut pairing, rear_ts - offset);
        match pairing.pair_for_rear(rear_ts) {
            RearPairing::Paired { slot, front_ts_ns } => {
                assert_eq!(slot, front_slot);
                assert_eq!(front_ts_ns, rear_ts - offset);
                used.push(front_ts_ns);
            }
            other => panic!("кадр {index}: ожидалась пара, получено {other:?}"),
        }
    }
    let counters = pairing.counters();
    assert_eq!(counters.pairs, 60);
    assert_eq!(counters.late_pairs, 0);
    assert_eq!(counters.front_reused, 0);
    assert_eq!(counters.front_skipped, 0);
    let mut unique = used.clone();
    unique.dedup();
    assert_eq!(unique.len(), used.len(), "кадр фронталки использован дважды");
    assert_fronts_accounted(&pairing, 60);
}

#[test]
fn front_lagging_in_phase_pairs_late_with_previous_front_instead_of_freezing() {
    let mut pairing = pairing();
    // Фронталка снимает на 7 мс ПОЗЖЕ задней: её кадр к выходу задней ещё не пришёл.
    let lag = 7_000_000;
    let mut previous_front = None;
    for index in 0..30 {
        let rear_ts = T0 + index * PERIOD_30;
        let decision = pairing.pair_for_rear(rear_ts);
        match (index, decision) {
            (0, RearPairing::NoFrontYet) => {}
            (_, RearPairing::Paired { front_ts_ns, .. }) => {
                assert_eq!(
                    Some(front_ts_ns),
                    previous_front,
                    "кадр {index}: свежайший прошлый кадр фронталки"
                );
            }
            (_, other) => panic!("кадр {index}: ожидалась пара, получено {other:?}"),
        }
        let front_ts = rear_ts + lag;
        push_front(&mut pairing, front_ts);
        previous_front = Some(front_ts);
    }
    let counters = pairing.counters();
    assert_eq!(counters.pairs, 29);
    assert_eq!(counters.late_pairs, 29);
    assert_eq!(counters.front_reused, 0, "карточка не замирает: {counters:?}");
    assert_eq!(counters.front_skipped, 0, "кадры фронталки не теряются: {counters:?}");
    assert_eq!(counters.rear_without_front, 1);
    assert_fronts_accounted(&pairing, 30);
}

#[test]
fn look_ahead_lag_keeps_fronts_in_ring_until_their_rear_output() {
    let mut pairing = pairing();
    // Выход задней отстаёт на 8 кадров look-ahead: кадры фронталки ждут в кольце.
    let look_ahead = 8;
    for index in 0..40 {
        push_front(&mut pairing, T0 + index * PERIOD_30 + 1_000_000);
        if index >= look_ahead {
            let rear_ts = T0 + (index - look_ahead) * PERIOD_30;
            assert!(
                matches!(pairing.pair_for_rear(rear_ts), RearPairing::Paired { front_ts_ns, .. }
                if front_ts_ns == rear_ts + 1_000_000)
            );
        }
    }
    let counters = pairing.counters();
    assert_eq!(counters.pairs, 32);
    assert_eq!(counters.front_skipped, 0);
    assert_eq!(pairing.awaiting(), 8);
    assert_fronts_accounted(&pairing, 40);
}

#[test]
fn slow_drift_slips_onto_reuse_or_skip_and_every_frame_stays_accounted() {
    let mut pairing = pairing();
    // Фронталка чуть медленнее (период +0,5 мс): фаза проходит полный период → проскальзывание.
    let front_period = PERIOD_30 + 500_000;
    let mut front_index = 0;
    let mut pushed = 0;
    for rear_index in 0..120 {
        let rear_ts = T0 + rear_index * PERIOD_30;
        while T0 + front_index * front_period <= rear_ts + PERIOD_30 / 2 {
            push_front(&mut pairing, T0 + front_index * front_period);
            front_index += 1;
            pushed += 1;
        }
        let _ = pairing.pair_for_rear(rear_ts);
    }
    let counters = pairing.counters();
    // Каждый выход задней — либо пара, либо повтор.
    assert_eq!(counters.pairs + counters.front_reused, 120);
    assert!(counters.front_reused >= 1, "{counters:?}");
    assert_eq!(counters.front_stalled_frames, 0, "проскальзывание — не простой");
    assert_fronts_accounted(&pairing, pushed);
}

#[test]
fn front_stall_longer_than_two_periods_freezes_card_and_counts_stalled_frames() {
    let mut pairing = pairing();
    let mut last_slot = None;
    for index in 0..5 {
        last_slot = Some(push_front(&mut pairing, T0 + index * PERIOD_30));
        assert!(matches!(
            pairing.pair_for_rear(T0 + index * PERIOD_30),
            RearPairing::Paired { .. }
        ));
    }
    let mut stalled = 0;
    let mut slipped = 0;
    for index in 5..11 {
        match pairing.pair_for_rear(T0 + index * PERIOD_30) {
            RearPairing::Reused { slot, stalled: stall } => {
                assert_eq!(Some(slot), last_slot, "карточка заморожена на последнем кадре");
                match stall {
                    FrontStall::Stalled => stalled += 1,
                    FrontStall::Slipped => slipped += 1,
                }
            }
            other => panic!("ожидался повтор, получено {other:?}"),
        }
    }
    let counters = pairing.counters();
    assert_eq!(counters.front_reused, 6);
    // Кадры 5 и 6 — не дольше 2 периодов (проскальзывание), кадры 7..10 — простой.
    assert_eq!(slipped, 2);
    assert_eq!(stalled, 4);
    assert_eq!(counters.front_stalled_frames, 4);
    assert_fronts_accounted(&pairing, 5);
}

#[test]
fn rear_stall_hands_leadership_to_front_then_rear_resumes_after_newer_output() {
    let mut pairing = pairing();
    for index in 0..3 {
        push_front(&mut pairing, T0 + index * PERIOD_30);
        let _ = pairing.pair_for_rear(T0 + index * PERIOD_30);
    }
    pairing.note_rear_stream_inactive();
    assert!(pairing.front_leads());
    for index in 3..13 {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        assert_eq!(
            pairing.note_front_output(slot, T0 + index * PERIOD_30),
            FrontOutputRole::QueuedToLead
        );
        let led = lead_to_file(&mut pairing, 2);
        assert_eq!(
            led,
            vec![LeadFrame {
                slot,
                front_ts_ns: T0 + index * PERIOD_30
            }]
        );
        assert_eq!(pairing.shown_slot(), Some(slot), "экран показывает ведущий кадр");
    }
    pairing.note_rear_stream_active(T0 + 13 * PERIOD_30);
    assert!(pairing.front_leads(), "ведение передаётся по метке, а не сразу");
    let slot = pairing.slot_for_next_front().expect("ячейка");
    assert_eq!(
        pairing.note_front_output(slot, T0 + 13 * PERIOD_30),
        FrontOutputRole::AwaitsRear
    );
    assert!(
        !pairing.front_leads(),
        "кадр не раньше метки первого кадра задней закрыл передачу"
    );
    assert_eq!(pairing.pair_for_rear(T0 + 12 * PERIOD_30), RearPairing::Superseded);
    assert!(matches!(
        pairing.pair_for_rear(T0 + 13 * PERIOD_30),
        RearPairing::Paired { .. }
    ));
    let counters = pairing.counters();
    assert_eq!(counters.front_master_frames, 10);
    assert_eq!(counters.rear_superseded, 1);
    assert_eq!(counters.pairs, 4);
    assert_fronts_accounted(&pairing, 14);
}

#[test]
fn rear_stall_with_look_ahead_leads_orphaned_fronts_first_in_timestamp_order_without_gap() {
    let mut pairing = pairing();
    let look_ahead = 6;
    // Задняя в look-ahead: выходы на 6 кадров позади фронталки.
    for index in 0..10 {
        push_front(&mut pairing, T0 + index * PERIOD_30);
        if index >= look_ahead {
            let _ = pairing.pair_for_rear(T0 + (index - look_ahead) * PERIOD_30);
        }
    }
    assert_eq!(pairing.counters().pairs, 4);
    assert_eq!(pairing.awaiting(), 6, "6 кадров ждут выходов задней из look-ahead");
    // Поток задней ушёл, look-ahead сброшен: эти выходы не придут — кадры встают в очередь ведения.
    pairing.note_rear_stream_inactive();
    let mut led_ts = Vec::new();
    for index in 10..14 {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        pairing.note_front_output(slot, T0 + index * PERIOD_30);
        led_ts.extend(lead_to_file(&mut pairing, 2).into_iter().map(|frame| frame.front_ts_ns));
    }
    // Очередь дописывается по два кадра на шаг, по возрастанию меток, без дыры с последней пары.
    led_ts.extend(
        lead_to_file(&mut pairing, usize::MAX)
            .into_iter()
            .map(|frame| frame.front_ts_ns),
    );
    let expected: Vec<i64> = (4..14).map(|index| T0 + index * PERIOD_30).collect();
    assert_eq!(led_ts, expected);
    assert_eq!(pairing.counters().front_master_frames, 10);
    assert_eq!(pairing.counters().front_skipped, 0);
    assert_fronts_accounted(&pairing, 14);
}

#[test]
fn lead_queue_cells_are_never_evicted_and_ring_reports_when_full() {
    let mut pairing = FrontPairing::new(VideoFps::Fps30, 3);
    pairing.note_rear_stream_inactive();
    for index in 0..3 {
        push_front(&mut pairing, T0 + index * PERIOD_30);
    }
    assert_eq!(pairing.slot_for_next_front(), None, "все ячейки в очереди ведения");
    let first = lead_to_file(&mut pairing, 1);
    assert_eq!(first.len(), 1);
    // Записанный кадр показывается — его ячейку тоже нельзя трогать.
    assert_eq!(pairing.slot_for_next_front(), None);
    let _ = lead_to_file(&mut pairing, 1);
    assert_eq!(
        pairing.slot_for_next_front(),
        Some(first[0].slot),
        "старшая записанная и уже не показываемая ячейка свободна"
    );
}

#[test]
fn fronts_older_than_one_period_are_skipped_and_never_paired_later() {
    let mut pairing = pairing();
    push_front(&mut pairing, T0 - 3 * PERIOD_30);
    push_front(&mut pairing, T0 - 2 * PERIOD_30);
    let fresh = push_front(&mut pairing, T0 + 2_000_000);
    assert_eq!(
        pairing.pair_for_rear(T0),
        RearPairing::Paired {
            slot: fresh,
            front_ts_ns: T0 + 2_000_000
        }
    );
    assert!(matches!(
        pairing.pair_for_rear(T0 + PERIOD_30),
        RearPairing::Reused { slot, .. } if slot == fresh
    ));
    let counters = pairing.counters();
    assert_eq!(counters.front_skipped, 2);
    assert_eq!(counters.pairs, 1);
    assert_eq!(counters.front_reused, 1);
    assert_fronts_accounted(&pairing, 3);
}

#[test]
fn ring_eviction_of_unpaired_front_is_counted_and_shown_slot_is_never_evicted() {
    let mut pairing = FrontPairing::new(VideoFps::Fps30, 3);
    let shown = push_front(&mut pairing, T0);
    assert!(matches!(pairing.pair_for_rear(T0), RearPairing::Paired { .. }));
    for index in 1..5 {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        assert_ne!(slot, shown, "показываемая ячейка не вытесняется");
        pairing.note_front_output(slot, T0 + index * PERIOD_30);
    }
    assert_eq!(pairing.counters().front_skipped, 2);
    assert_fronts_accounted(&pairing, 5);
}

#[test]
fn front_stream_end_skips_waiting_frames_and_clears_card() {
    let mut pairing = pairing();
    push_front(&mut pairing, T0);
    assert!(matches!(pairing.pair_for_rear(T0), RearPairing::Paired { .. }));
    push_front(&mut pairing, T0 + PERIOD_30);
    push_front(&mut pairing, T0 + 2 * PERIOD_30);
    pairing.note_front_stream_ended();
    assert_eq!(pairing.shown_slot(), None);
    assert_eq!(pairing.counters().front_skipped, 2);
    assert_eq!(pairing.pair_for_rear(T0 + PERIOD_30), RearPairing::NoFrontYet);
    assert_fronts_accounted(&pairing, 3);
}

#[test]
fn unsubmitted_front_is_forgotten_and_counted_as_skipped() {
    let mut pairing = pairing();
    let slot = push_front(&mut pairing, T0);
    pairing.forget_unsubmitted_front(slot);
    assert_eq!(pairing.counters().front_skipped, 1);
    assert_eq!(
        pairing.pair_for_rear(T0),
        RearPairing::NoFrontYet,
        "незаписанный кадр не идёт в пару"
    );
    assert_fronts_accounted(&pairing, 1);
}

#[test]
fn rear_before_any_front_goes_without_card() {
    let mut pairing = pairing();
    assert_eq!(pairing.pair_for_rear(T0), RearPairing::NoFrontYet);
    assert_eq!(pairing.counters().rear_without_front, 1);
    assert_eq!(pairing.shown_slot(), None);
}

#[test]
fn lead_frame_that_did_not_reach_the_encoder_is_not_counted_as_written_and_does_not_supersede_rear() {
    let mut pairing = pairing();
    pairing.note_rear_stream_inactive();
    let first_slot = pairing.slot_for_next_front().expect("ячейка");
    pairing.note_front_output(first_slot, T0);
    let second_slot = pairing.slot_for_next_front().expect("ячейка");
    pairing.note_front_output(second_slot, T0 + PERIOD_30);
    let led = pairing.take_lead_frames(2, LeadDestination::File);
    assert_eq!(led.len(), 2);
    // Первый ведущий кадр поставлен в кодер, второй — нет (кодер занят).
    pairing.note_lead_written(led[0]);
    pairing.note_lead_unwritten(led[1]);
    let counters = pairing.counters();
    assert_eq!((counters.front_master_frames, counters.lead_frames_unwritten), (1, 1));
    pairing.note_rear_stream_active(T0 + 2 * PERIOD_30);
    // Метка выхода задней между двумя ведущими: кадр второго не в файле, поэтому выход задней не вытеснен.
    let slot = pairing.slot_for_next_front().expect("ячейка");
    pairing.note_front_output(slot, T0 + 2 * PERIOD_30);
    assert!(
        matches!(
            pairing.pair_for_rear(T0 + PERIOD_30),
            RearPairing::Paired { .. } | RearPairing::Reused { .. }
        ),
        "метка второго ведущего кадра не занята (он не записан)"
    );
    assert_eq!(
        pairing.pair_for_rear(T0),
        RearPairing::Superseded,
        "метка записанного ведущего кадра занята"
    );
    assert_fronts_accounted(&pairing, 3);
}

#[test]
fn lead_frames_in_preview_free_the_queue_without_counting_or_superseding() {
    let mut pairing = pairing();
    pairing.note_rear_stream_inactive();
    for index in 0..3 {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        pairing.note_front_output(slot, T0 + index * PERIOD_30);
        // Превью без кодера: писать некуда.
        assert!(pairing.take_lead_frames(2, LeadDestination::PreviewOnly).is_empty());
    }
    let counters = pairing.counters();
    assert_eq!((counters.front_master_frames, counters.lead_frames_unwritten), (0, 0));
    assert!(
        pairing.take_lead_frames(10, LeadDestination::File).is_empty(),
        "очередь ведения пуста: кадры превью ушли"
    );
    pairing.note_rear_stream_active(T0 + 3 * PERIOD_30);
    let slot = pairing.slot_for_next_front().expect("ячейка");
    pairing.note_front_output(slot, T0 + 3 * PERIOD_30);
    assert!(!pairing.front_leads());
    assert!(
        matches!(
            pairing.pair_for_rear(T0 + PERIOD_30),
            RearPairing::Reused { .. } | RearPairing::Paired { .. }
        ),
        "в превью выходы задней не вытесняются: файла нет"
    );
    assert_eq!(pairing.counters().rear_superseded, 0);
}

/// Сколько периодов (по меткам) остаётся без кадров файла между соседними записанными кадрами: ведущие кадры
/// фронталки и выходы задней, записанные в файл, по возрастанию меток. Дыра — разность больше одного периода.
fn largest_gap_in_file(written_ts: &mut [i64]) -> i64 {
    written_ts.sort_unstable();
    written_ts.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap_or(0)
}

#[test]
fn rear_return_keeps_leading_fronts_older_than_first_rear_frame_so_the_file_has_no_gap() {
    // Задняя вернулась с первым кадром R, но кадры фронталки старше R дошли до рендера ПОЗЖЕ (у фронталки задержка
    // больше), а выходы задней появятся только через look-ahead. Дыры в метках файла быть не должно.
    let look_ahead = 6;
    let mut pairing = pairing();
    let first_rear = T0 + 10 * PERIOD_30;
    pairing.note_rear_stream_inactive();
    let mut file_ts = Vec::new();
    // Фронталка вела до R - 3 периода включительно.
    for index in 0..=7 {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        pairing.note_front_output(slot, T0 + index * PERIOD_30);
        file_ts.extend(lead_to_file(&mut pairing, 2).into_iter().map(|frame| frame.front_ts_ns));
    }
    // Кадр задней R пришёл раньше, чем кадры фронталки R - 2 и R - 1 периода.
    pairing.note_rear_stream_active(first_rear);
    for index in 8..=9 {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        assert_eq!(
            pairing.note_front_output(slot, T0 + index * PERIOD_30),
            FrontOutputRole::QueuedToLead,
            "кадр фронталки {index} строго раньше первого кадра задней ведёт файл"
        );
        file_ts.extend(lead_to_file(&mut pairing, 2).into_iter().map(|frame| frame.front_ts_ns));
    }
    // Дальше: кадры фронталки ждут выходов задней, которые отстают на look-ahead.
    let mut fronts_pushed = 10;
    for index in 10..(10 + 12) {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        pairing.note_front_output(slot, T0 + index * PERIOD_30);
        fronts_pushed += 1;
        assert!(
            lead_to_file(&mut pairing, 2).is_empty(),
            "после метки R файл ведёт задняя"
        );
        if index >= 10 + look_ahead {
            let rear_ts = T0 + (index - look_ahead) * PERIOD_30;
            match pairing.pair_for_rear(rear_ts) {
                RearPairing::Paired { .. } | RearPairing::Reused { .. } => file_ts.push(rear_ts),
                other => panic!("выход задней {rear_ts}: {other:?}"),
            }
        }
    }
    assert_eq!(
        pairing.counters().rear_superseded,
        0,
        "ведущие кадры не заняли метки выходов задней"
    );
    assert!(
        largest_gap_in_file(&mut file_ts) <= PERIOD_30,
        "в метках файла дыра: {file_ts:?}"
    );
    assert_eq!(pairing.counters().front_master_frames, 10);
    assert_fronts_accounted(&pairing, fronts_pushed);
}

#[test]
fn rear_return_hands_back_queued_fronts_that_the_rear_outputs_will_cover() {
    let mut pairing = pairing();
    pairing.note_rear_stream_inactive();
    for index in 0..4 {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        pairing.note_front_output(slot, T0 + index * PERIOD_30);
    }
    // Очередь ведения не вычерпана; первый кадр задней — на метке третьего кадра фронталки.
    pairing.note_rear_stream_active(T0 + 2 * PERIOD_30);
    let led: Vec<i64> = lead_to_file(&mut pairing, usize::MAX)
        .into_iter()
        .map(|frame| frame.front_ts_ns)
        .collect();
    assert_eq!(
        led,
        vec![T0, T0 + PERIOD_30],
        "ведут только кадры строго раньше первого кадра задней"
    );
    assert_eq!(pairing.awaiting(), 2, "остальные ждут выходов задней");
    assert!(matches!(
        pairing.pair_for_rear(T0 + 2 * PERIOD_30),
        RearPairing::Paired { front_ts_ns, .. } if front_ts_ns == T0 + 2 * PERIOD_30
    ));
    // Повторный вызов на каждом кадре задней ничего не меняет.
    pairing.note_rear_stream_active(T0 + 3 * PERIOD_30);
    assert_eq!(pairing.counters().rear_superseded, 0);
    assert_fronts_accounted(&pairing, 4);
}

#[test]
fn the_superseded_question_matches_the_later_pairing_and_changes_nothing_itself() {
    let mut pairing = pairing();
    // До первого ведущего кадра метки заняты не были: ни одна задняя не вытеснена.
    assert!(!pairing.is_rear_superseded(T0));
    push_front(&mut pairing, T0);
    pairing.note_rear_stream_inactive();
    for index in 1..4 {
        let slot = pairing.slot_for_next_front().expect("ячейка");
        pairing.note_front_output(slot, T0 + index * PERIOD_30);
        lead_to_file(&mut pairing, 2);
    }
    let before = pairing.counters();
    // Метка, которую заняли ведущие кадры, вытеснена; метка позже последнего ведущего кадра — нет.
    assert!(pairing.is_rear_superseded(T0 + 2 * PERIOD_30));
    assert!(!pairing.is_rear_superseded(T0 + 4 * PERIOD_30));
    assert_eq!(
        pairing.counters(),
        before,
        "вопрос не считает вытеснение: счётчики те же"
    );
    // Ответ совпадает с тем, что решит пара того же кадра.
    assert_eq!(pairing.pair_for_rear(T0 + 2 * PERIOD_30), RearPairing::Superseded);
    assert_eq!(pairing.counters().rear_superseded, before.rear_superseded + 1);
}
