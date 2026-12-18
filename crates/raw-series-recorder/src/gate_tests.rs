//! Тесты границы сцены: чистый автомат без потоков и камер.

use raw_series::scene::{FramesNotRecorded, SceneEnding};

use super::*;

fn seq(number: u64) -> FrameSequence {
    FrameSequence(number)
}

fn at(nanos: i64) -> SensorTimestamp {
    SensorTimestamp::from_nanos(nanos)
}

fn main_fate(gate: &SceneGate, number: u64, held: usize) -> FrameFate {
    gate.decide(SceneStream::Main, seq(number), at(number as i64 * 10), held, 2)
}

#[test]
fn frames_are_discarded_until_a_boundary_is_proposed() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    assert_eq!(main_fate(&gate, 5, 0), FrameFate::Discard);
    assert_eq!(gate.status(), GateStatus::Closed);
}

#[test]
fn proposed_boundary_holds_frames_from_s_and_discards_earlier_ones() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(10)).expect("S впереди");

    assert_eq!(main_fate(&gate, 9, 0), FrameFate::Discard);
    assert_eq!(main_fate(&gate, 10, 0), FrameFate::Hold { epoch: 1 });
    assert_eq!(main_fate(&gate, 11, 1), FrameFate::Hold { epoch: 1 });
}

#[test]
fn confirmed_boundary_records_from_s_even_when_s_has_not_arrived_yet() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(10)).expect("S впереди");
    gate.confirm(seq(10)).expect("подтверждение");

    assert_eq!(main_fate(&gate, 9, 0), FrameFate::Discard);
    assert_eq!(main_fate(&gate, 10, 0), FrameFate::Record);
    assert_eq!(main_fate(&gate, 11, 0), FrameFate::Record);
}

#[test]
fn proposing_a_boundary_already_passed_is_refused_with_the_last_seen_frame() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    main_fate(&gate, 20, 0);

    let refusal = gate.propose(seq(20));

    assert_eq!(
        refusal,
        Err(GateError::AlreadyPast {
            requested: seq(20),
            last_seen: seq(20)
        })
    );
    assert_eq!(gate.status(), GateStatus::Closed, "отказ границу не двигает");
    gate.propose(seq(21)).expect("следующий номер ещё впереди");
}

#[test]
fn hold_limit_refuses_the_start_and_only_cancel_leaves_the_state() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(1)).expect("S впереди");

    assert_eq!(main_fate(&gate, 1, 2), FrameFate::HoldRefused);

    assert_eq!(gate.status(), GateStatus::HoldOverflowed { from: seq(1) });
    assert_eq!(gate.confirm(seq(1)), Err(GateError::HoldOverflowed { from: seq(1) }));
    assert_eq!(
        main_fate(&gate, 2, 0),
        FrameFate::Discard,
        "после отказа кадры не придерживаются"
    );
    gate.cancel(seq(1)).expect("отмена");
    assert_eq!(gate.status(), GateStatus::Closed);
}

#[test]
fn confirm_and_cancel_check_the_boundary_number_and_the_state() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    assert_eq!(gate.confirm(seq(1)), Err(GateError::NotProposed));
    assert_eq!(gate.cancel(seq(1)), Err(GateError::NotProposed));
    gate.propose(seq(5)).expect("S впереди");
    assert_eq!(
        gate.confirm(seq(6)),
        Err(GateError::SequenceMismatch {
            expected: seq(5),
            got: seq(6)
        })
    );
    assert_eq!(
        gate.propose(seq(9)),
        Err(GateError::AlreadyProposed {
            current: GateStatus::Proposed { from: seq(5) }
        })
    );
    gate.confirm(seq(5)).expect("подтверждение");
    assert_eq!(gate.cancel(seq(5)), Err(GateError::AlreadyConfirmed { from: seq(5) }));
}

#[test]
fn a_new_proposal_gets_a_new_epoch_so_old_held_frames_can_be_told_apart() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(5)).expect("S впереди");
    assert_eq!(main_fate(&gate, 5, 0), FrameFate::Hold { epoch: 1 });
    gate.cancel(seq(5)).expect("отмена");
    // Кадр 5 уже взят в работу: новая граница обязана быть дальше.
    gate.propose(seq(6)).expect("следующая граница");
    assert_eq!(main_fate(&gate, 6, 0), FrameFate::Hold { epoch: 2 });
}

#[test]
fn secondary_stream_waits_for_the_main_start_and_then_follows_its_timestamp() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(100)).expect("S впереди");
    gate.confirm(seq(100)).expect("подтверждение");

    // Метка основного ещё неизвестна: вторичный придерживает.
    assert_eq!(
        gate.decide(SceneStream::Secondary, seq(7), at(900), 0, 2),
        FrameFate::Hold { epoch: 1 }
    );
    // Основной пишет кадр S с меткой 1000: от неё и начинается вторичный.
    gate.decide(SceneStream::Main, seq(100), at(1_000), 0, 2);
    assert_eq!(gate.main_start(), Some(at(1_000)));
    assert_eq!(
        gate.decide(SceneStream::Secondary, seq(8), at(999), 0, 2),
        FrameFate::Discard
    );
    assert_eq!(
        gate.decide(SceneStream::Secondary, seq(9), at(1_000), 0, 2),
        FrameFate::Record
    );
}

#[test]
fn a_loss_while_the_boundary_is_only_proposed_refuses_the_start_instead_of_ending_a_scene() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(10)).expect("S впереди");

    assert_eq!(
        gate.classify_loss(SceneStream::Main, seq(9), at(90)),
        LossImpact::NotInScene
    );
    assert_eq!(
        gate.classify_loss(SceneStream::Main, seq(10), at(100)),
        LossImpact::RefusesStart
    );

    assert_eq!(gate.status(), GateStatus::HoldOverflowed { from: seq(10) });
}

#[test]
fn after_the_scene_has_ended_a_lost_or_discarded_frame_is_not_part_of_the_scene() {
    let latch = Arc::new(EndLatch::default());
    let gate = SceneGate::new(Arc::clone(&latch));
    gate.propose(seq(1)).expect("S впереди");
    gate.confirm(seq(1)).expect("подтверждение");
    // Пока сцена идёт, потеря кадра сцены её кончает.
    assert_eq!(
        gate.classify_loss(SceneStream::Main, seq(5), at(50)),
        LossImpact::EndsScene
    );

    assert_eq!(
        latch.decide(SceneEnding::SizeLimit),
        crate::end_latch::EndOutcome::Decided
    );

    // После конца по пределу кадры ещё приходят и могут переполнить очередь: это не потеря сцены и не пропуск.
    assert_eq!(
        gate.classify_loss(SceneStream::Main, seq(12), at(120)),
        LossImpact::NotInScene
    );
    assert_eq!(
        gate.classify_loss(SceneStream::Secondary, seq(7), at(121)),
        LossImpact::NotInScene
    );
    assert_eq!(
        gate.classify_discarded_on_stream_change(SceneStream::Main, dropped(14, 2)),
        DiscardImpact::NotInScene
    );
    // Причина конца не подменена.
    assert_eq!(latch.ending(), Some(SceneEnding::SizeLimit));
}

#[test]
fn cancel_forgets_the_main_start_stamp_of_the_cancelled_boundary() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(5)).expect("S впереди");
    main_fate(&gate, 5, 0);
    assert_eq!(gate.main_start(), Some(at(50)));
    gate.cancel(seq(5)).expect("отмена");
    assert_eq!(gate.main_start(), None);
}

#[test]
fn pause_and_end_gate_frames_and_boundary_moves() {
    let latch = Arc::new(EndLatch::default());
    let gate = SceneGate::new(Arc::clone(&latch));
    gate.propose(seq(1)).expect("S впереди");
    gate.confirm(seq(1)).expect("подтверждение");
    gate.begin_pause().expect("пауза");
    assert_eq!(main_fate(&gate, 2, 0), FrameFate::Discard);
    assert_eq!(
        gate.classify_loss(SceneStream::Main, seq(3), at(30)),
        LossImpact::NotInScene
    );
    gate.end_pause();
    assert_eq!(
        gate.classify_loss(SceneStream::Main, seq(3), at(30)),
        LossImpact::EndsScene
    );
    assert_eq!(
        gate.classify_loss(SceneStream::Main, seq(0), at(0)),
        LossImpact::NotInScene,
        "до границы"
    );

    latch.decide(SceneEnding::Stopped);
    assert_eq!(gate.propose(seq(50)), Err(GateError::SceneEnded));
}

#[test]
fn secondary_frames_not_newer_than_the_last_main_frame_cannot_start_the_scene() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(100)).expect("S впереди");
    // Основной поток дошёл до метки 500 (кадр 40 < S).
    gate.decide(SceneStream::Main, seq(40), at(500), 0, 2);

    assert_eq!(
        gate.decide(SceneStream::Secondary, seq(1), at(500), 0, 2),
        FrameFate::Discard
    );
    assert_eq!(
        gate.decide(SceneStream::Secondary, seq(2), at(499), 0, 2),
        FrameFate::Discard
    );
    assert_eq!(
        gate.decide(SceneStream::Secondary, seq(3), at(501), 0, 2),
        FrameFate::Hold { epoch: 1 },
        "кадр новее последнего основного ещё может быть началом сцены"
    );
    assert_eq!(
        gate.classify_loss(SceneStream::Secondary, seq(1), at(400)),
        LossImpact::NotInScene,
        "потеря старого вторичного кадра сцену не портит"
    );
}

/// Пропуск из `count` подряд идущих кадров, последний — `last`.
fn dropped(last: u64, count: u64) -> FramesNotRecorded {
    FramesNotRecorded::new(
        std::num::NonZeroU64::new(count).expect("кадры есть"),
        seq(last + 1 - count),
        seq(last),
    )
    .expect("описание годится")
}

fn confirmed_gate_at(boundary: u64) -> SceneGate {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(boundary)).expect("S впереди");
    gate.confirm(seq(boundary)).expect("подтверждение");
    gate
}

#[test]
fn frames_dropped_by_a_stream_change_while_recording_are_a_named_gap_clipped_at_the_boundary() {
    let gate = confirmed_gate_at(10);

    assert_eq!(
        gate.classify_discarded_on_stream_change(SceneStream::Main, dropped(20, 3)),
        DiscardImpact::Gap(dropped(20, 3)),
        "выброшены кадры 18..=20: все в сцене"
    );
    assert_eq!(
        gate.classify_discarded_on_stream_change(SceneStream::Main, dropped(11, 4)),
        DiscardImpact::Gap(dropped(11, 2)),
        "выброшены кадры 8..=11, а сцена с 10: в ней только 10 и 11"
    );
    assert_eq!(
        gate.classify_discarded_on_stream_change(SceneStream::Main, dropped(9, 2)),
        DiscardImpact::NotInScene,
        "кадры раньше границы к сцене не относятся"
    );
    assert_eq!(
        gate.status(),
        GateStatus::Confirmed { from: seq(10) },
        "решение не двигает границу"
    );
}

#[test]
fn frames_dropped_while_the_gate_is_closed_or_paused_are_not_the_scenes_business() {
    let closed = SceneGate::new(Arc::new(EndLatch::default()));
    assert_eq!(
        closed.classify_discarded_on_stream_change(SceneStream::Main, dropped(20, 3)),
        DiscardImpact::NotInScene
    );
    assert_eq!(closed.status(), GateStatus::Closed);

    let paused = confirmed_gate_at(10);
    paused.begin_pause().expect("пауза");
    assert_eq!(
        paused.classify_discarded_on_stream_change(SceneStream::Main, dropped(20, 3)),
        DiscardImpact::NotInScene,
        "на паузе кадры и так не пишутся"
    );
}

#[test]
fn frames_of_the_scene_start_dropped_before_confirmation_refuse_the_start() {
    let gate = SceneGate::new(Arc::new(EndLatch::default()));
    gate.propose(seq(10)).expect("S впереди");

    assert_eq!(
        gate.classify_discarded_on_stream_change(SceneStream::Main, dropped(8, 3)),
        DiscardImpact::NotInScene,
        "кадры до S: начало сцены цело"
    );
    assert_eq!(gate.status(), GateStatus::Proposed { from: seq(10) });

    assert_eq!(
        gate.classify_discarded_on_stream_change(SceneStream::Main, dropped(12, 3)),
        DiscardImpact::RefusesStart,
        "выброшены кадры 10..=12: сцена начиналась бы с дырой"
    );
    assert_eq!(gate.status(), GateStatus::HoldOverflowed { from: seq(10) });
}

#[test]
fn the_secondary_stream_is_judged_conservatively_because_dropped_frames_have_no_timestamps() {
    let confirmed = confirmed_gate_at(10);
    assert_eq!(
        confirmed.classify_discarded_on_stream_change(SceneStream::Secondary, dropped(3, 2)),
        DiscardImpact::Gap(dropped(3, 2)),
        "номера второй камеры с границей основной не сравнить: пропуск называется целиком"
    );

    let proposed = SceneGate::new(Arc::new(EndLatch::default()));
    proposed.propose(seq(10)).expect("S впереди");
    assert_eq!(
        proposed.classify_discarded_on_stream_change(SceneStream::Secondary, dropped(3, 2)),
        DiscardImpact::RefusesStart
    );
}
