//! Запись сцены от границы до закрытия: кадры, полный ответ камеры, разгон, снимок состояния.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use common::*;
use raw_series::scene::{SceneEnding, SceneStream};
use raw_series_recorder::{ScenePhase, StopReason};

#[test]
fn scene_frames_are_bit_for_bit_what_the_camera_gave_with_their_full_results() {
    let rig = SceneRig::new("bit-for-bit");
    let run = rig.prepare_ok("scene-bits");
    let boundary = rig.start_recording(&run, 3);
    // Кадр без полного ответа: он пишется без капли и считается.
    rig.main
        .frames_without_full_result
        .lock()
        .unwrap()
        .insert(boundary.0 + 4);

    rig.main.offer_settled(3 + 10);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(
        sequences,
        (boundary.0..boundary.0 + 10).collect::<Vec<_>>(),
        "в сцене ровно кадры от границы, номера подряд"
    );
    for (index, sequence) in sequences.iter().enumerate() {
        assert_eq!(
            recorded_bytes(&mut reader, SceneStream::Main, index as u64),
            rig.main.bytes_of(*sequence),
            "кадр {sequence} записан побитово"
        );
        let frame = reader
            .frame(SceneStream::Main, raw_series::FrameIndex(index as u64))
            .expect("кадр читается");
        if *sequence == boundary.0 + 4 {
            assert!(frame.raw_result.is_none(), "кадр без ответа камеры записан без него");
        } else {
            let blob = frame.raw_result.expect("у кадра есть полный ответ камеры");
            assert_eq!(blob.read().expect("капля читается"), rig.main.full_result_of(*sequence));
        }
    }
}

#[test]
fn frames_before_the_boundary_are_not_in_the_scene_and_go_back_to_the_camera() {
    let rig = SceneRig::new("before-boundary");
    let run = rig.prepare_ok("scene-before");
    let boundary = rig.start_recording(&run, 5);

    rig.main.offer_settled(5 + 4);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(sequences.first(), Some(&boundary.0));
    assert!(sequences.iter().all(|sequence| *sequence >= boundary.0));
    assert_eq!(sequences.len(), 4);
}

#[test]
fn warm_up_ends_on_the_first_frame_at_or_after_the_warm_up_duration() {
    let rig = SceneRig::new("warm-up");
    let run = rig.prepare_ok("scene-warm");
    let boundary = rig.start_recording(&run, 2);
    let warm_up_nanos = i64::from(rig.config.warm_up_ms) * 1_000_000;

    rig.main.offer_settled(2 + 20);
    wait_for("разгон отмечен", || {
        run.scene.snapshot().warm_up_end.is_some()
    });
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    let first_timestamp = rig.main.timestamp_of(boundary.0).as_nanos();
    let reader = finished.reader();
    assert!(reader.has_useful_part());
    let marked = reader.warm_up().end_frame().expect("разгон кончился");
    assert!(marked.sensor_timestamp.as_nanos() - first_timestamp >= warm_up_nanos);
    // Предыдущий кадр ещё в разгоне: отметка стоит на ПЕРВОМ подходящем кадре.
    let previous = rig.main.timestamp_of(marked.sequence.0 - 1).as_nanos();
    assert!(
        previous - first_timestamp < warm_up_nanos,
        "кадр раньше уже мог закончить разгон"
    );
    let journal = events_named(&finished.journal_lines, "scene_warm_up_ended");
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0]["seq"], marked.sequence.0);
    assert_eq!(
        event_names(&finished.journal_lines),
        ["scene_started", "scene_warm_up_ended", "scene_ended"],
        "события сцены идут в порядке жизни сцены"
    );
}

#[test]
fn a_scene_stopped_before_warm_up_ends_has_no_useful_part() {
    let rig = SceneRig::new("short-scene");
    let run = rig.prepare_ok("scene-short");
    rig.start_recording(&run, 2);

    rig.main.offer_settled(2 + 2);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    let reader = finished.reader();
    assert!(!reader.has_useful_part(), "в сцене один разгон");
    assert!(events_named(&finished.journal_lines, "scene_warm_up_ended").is_empty());
}

#[test]
fn snapshot_follows_the_scene_from_awaiting_gate_to_warm_up_to_recording() {
    let rig = SceneRig::new("snapshot");
    let run = rig.prepare_ok("scene-snap");
    let before = run.scene.snapshot();
    assert_eq!(before.phase, ScenePhase::AwaitingGate);
    assert_eq!(before.main.frames_written, 0);
    let full_useful = before.useful_remaining.expect("скорость известна");

    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 2);
    wait_for("кадры записаны", || {
        run.scene.snapshot().main.frames_written >= 2
    });
    let warming = run.scene.snapshot();
    assert!(
        matches!(warming.phase, ScenePhase::WarmingUp { .. }),
        "{:?}",
        warming.phase
    );
    assert_eq!(
        warming.useful_remaining,
        Some(full_useful),
        "в разгоне полезный остаток — вся полезная ёмкость"
    );

    rig.main.offer_settled(20);
    wait_for("разгон кончился", || {
        run.scene.snapshot().phase == ScenePhase::Recording
    });
    let recording = run.scene.snapshot();
    assert!(
        recording.useful_remaining.expect("известен") < full_useful,
        "с записью остаток убывает"
    );
    assert!(recording.main.bytes_written > 0);

    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();
    finished.assert_verifies();
}
