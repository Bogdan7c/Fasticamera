//! Граница старта (E98): придержанные кадры, подтверждение, отмена, «граница уже пройдена», предел придержанных.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use camera_contract::frame_passport::FrameSequence;
use common::*;
use raw_series::scene::{SceneEnding, SceneStream};
use raw_series_recorder::{GateError, GateStatus, ScenePhase, StopReason};

/// Ждёт, пока рекордер придержит `count` кадров (копии в ячейках; камере буферы уже возвращены).
fn wait_until_camera_got_everything_back(rig: &SceneRig) {
    rig.main.settle();
}

#[test]
fn held_frames_are_copies_the_camera_gets_its_buffers_back_and_confirm_writes_them_in_order() {
    let rig = SceneRig::new("held-confirm");
    let run = rig.prepare_ok("scene-held");
    let boundary = FrameSequence(rig.next_main_sequence() + 2);
    run.scene.propose_gate(boundary).expect("граница впереди");

    rig.main.offer_settled(2 + 2); // два до границы и два придержанных
    wait_until_camera_got_everything_back(&rig);
    assert_eq!(
        run.scene.snapshot().main.frames_written,
        0,
        "до подтверждения в сцену ничего не пишется"
    );
    assert_eq!(
        rig.main.stream.counters().frames_outstanding,
        0,
        "камера получила буферы назад"
    );
    run.scene.confirm_gate(boundary).expect("подтверждение");
    rig.main.offer_settled(2);

    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();
    assert_eq!(finished.ending, SceneEnding::Stopped, "{:?}", finished.journal_lines);
    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(
        sequences,
        (boundary.0..boundary.0 + 4).collect::<Vec<_>>(),
        "придержанные легли первыми и по порядку"
    );
    for (index, sequence) in sequences.iter().enumerate() {
        assert_eq!(
            recorded_bytes(&mut reader, SceneStream::Main, index as u64),
            rig.main.bytes_of(*sequence)
        );
    }
    let started = events_named(&finished.journal_lines, "scene_started");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["first_sequence"], boundary.0);
}

#[test]
fn cancel_gate_returns_held_frames_and_a_new_boundary_records_only_from_itself() {
    let rig = SceneRig::new("held-cancel");
    let run = rig.prepare_ok("scene-cancel");
    let first = FrameSequence(rig.next_main_sequence() + 1);
    run.scene.propose_gate(first).expect("граница впереди");
    rig.main.offer_settled(1 + 2);
    run.scene.cancel_gate(first).expect("отмена");
    assert_eq!(run.scene.snapshot().gate, GateStatus::Closed);

    let second = FrameSequence(rig.next_main_sequence() + 2);
    run.scene.propose_gate(second).expect("новая граница");
    run.scene.confirm_gate(second).expect("подтверждение");
    rig.main.offer_settled(2 + 3);

    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();
    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(
        sequences,
        (second.0..second.0 + 3).collect::<Vec<_>>(),
        "кадры отменённой границы в сцену не попали"
    );
    assert_eq!(
        events_named(&finished.journal_lines, "scene_started")[0]["first_sequence"],
        second.0
    );
}

#[test]
fn proposing_a_boundary_the_stream_has_already_passed_is_refused_with_the_last_seen_frame() {
    let rig = SceneRig::new("already-past");
    let run = rig.prepare_ok("scene-past");
    rig.main.offer_settled(5);
    let last_seen = rig.next_main_sequence() - 1;

    let refusal = run.scene.propose_gate(FrameSequence(last_seen));

    assert_eq!(
        refusal,
        Err(GateError::AlreadyPast {
            requested: FrameSequence(last_seen),
            last_seen: FrameSequence(last_seen),
        })
    );
    assert_eq!(
        run.scene.snapshot().gate,
        GateStatus::Closed,
        "отказ границу не двигает"
    );
    run.scene
        .propose_gate(FrameSequence(last_seen + 1))
        .expect("следующий номер ещё впереди");
    run.scene.cancel_gate(FrameSequence(last_seen + 1)).expect("отмена");
    drop(run);
    rig.assert_no_leaked_leases();
}

#[test]
fn more_held_frames_than_the_limit_refuse_the_start_and_only_cancel_recovers() {
    let rig = SceneRig::new("hold-overflow");
    let run = rig.prepare_ok("scene-overflow");
    let boundary = FrameSequence(rig.next_main_sequence() + 1);
    run.scene.propose_gate(boundary).expect("граница впереди");

    // Предел — 3 придержанных кадра; приходит больше.
    rig.main.offer_settled(1 + 5);

    assert_eq!(run.scene.snapshot().gate, GateStatus::HoldOverflowed { from: boundary });
    assert_eq!(
        run.scene.confirm_gate(boundary),
        Err(GateError::HoldOverflowed { from: boundary }),
        "подтвердить нельзя: придерживать больше нечем"
    );
    run.scene.cancel_gate(boundary).expect("отмена выводит из отказа");
    let retry = FrameSequence(rig.next_main_sequence() + 1);
    run.scene.propose_gate(retry).expect("повторная граница");
    run.scene.confirm_gate(retry).expect("подтверждение");
    rig.main.offer_settled(1 + 2);

    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();
    assert_eq!(finished.ending, SceneEnding::Stopped, "отказ старта не конец сцены");
    let mut reader = finished.reader();
    assert_eq!(
        recorded_sequences(&mut reader, SceneStream::Main),
        (retry.0..retry.0 + 2).collect::<Vec<_>>()
    );
}

#[test]
fn confirming_twice_and_confirming_a_wrong_number_are_told_apart() {
    let rig = SceneRig::new("confirm-errors");
    let run = rig.prepare_ok("scene-errors");
    assert_eq!(run.scene.confirm_gate(FrameSequence(1)), Err(GateError::NotProposed));
    let boundary = FrameSequence(rig.next_main_sequence() + 1);
    run.scene.propose_gate(boundary).expect("граница впереди");
    assert_eq!(
        run.scene.confirm_gate(FrameSequence(boundary.0 + 1)),
        Err(GateError::SequenceMismatch {
            expected: boundary,
            got: FrameSequence(boundary.0 + 1)
        })
    );
    run.scene.confirm_gate(boundary).expect("подтверждение");
    assert_eq!(
        run.scene.confirm_gate(boundary),
        Err(GateError::AlreadyConfirmed { from: boundary })
    );
    assert_eq!(
        run.scene.cancel_gate(boundary),
        Err(GateError::AlreadyConfirmed { from: boundary })
    );
    assert_eq!(
        run.scene.snapshot().phase,
        ScenePhase::WarmingUp {
            remaining: std::time::Duration::from_millis(u64::from(rig.config.warm_up_ms))
        }
    );
    let events_before_stop = rig.stop_and_finish(run, StopReason::ByUser);
    assert_eq!(
        events_named(&events_before_stop.journal_lines, "scene_started").len(),
        1,
        "повторное подтверждение второго события не пишет"
    );
    rig.assert_no_leaked_leases();
}
