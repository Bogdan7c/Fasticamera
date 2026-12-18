//! Жизненный цикл ручек сцены: брошенная сцена закрывается честно, причины остановки доходят до манифеста.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use common::*;
use raw_series::scene::{SceneCompletion, SceneEnding, SceneProblem, SceneReader, SceneStream, verify_scene};
use raw_series_recorder::StopReason;

fn completion_of(directory: &std::path::Path) -> SceneCompletion {
    SceneReader::open(directory)
        .expect("сцена открывается")
        .completion()
        .clone()
}

#[test]
fn a_scene_dropped_before_the_boundary_is_closed_with_a_named_reason_and_returns_the_camera() {
    let rig = SceneRig::new("drop-early");
    let run = rig.prepare_ok("scene-drop-early");
    let directory = run.directory.clone();

    drop(run.scene);
    rig.assert_no_leaked_leases();

    assert!(
        matches!(
            completion_of(&directory),
            SceneCompletion::Ended {
                ending: SceneEnding::WriteFailed { .. }
            }
        ),
        "манифест не остался со статусом «идёт»"
    );
    // Камера свободна: поток можно взять снова и он отдаёт кадры (очередь вернулась камере).
    rig.main.offer_settled(2);
    rig.assert_no_leaked_leases();
}

#[test]
fn a_scene_dropped_mid_recording_keeps_the_frames_written_so_far() {
    let rig = SceneRig::new("drop-mid");
    let run = rig.prepare_ok("scene-drop-mid");
    let directory = run.directory.clone();
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 5);
    wait_for("кадры записаны", || {
        run.scene.snapshot().main.frames_written == 5
    });

    drop(run.scene);
    rig.assert_no_leaked_leases();

    let mut reader = SceneReader::open(&directory).expect("сцена открывается");
    assert_eq!(
        recorded_sequences(&mut reader, SceneStream::Main),
        (boundary.0..boundary.0 + 5).collect::<Vec<_>>()
    );
    // Единственная находка проверки — честно названное отсутствие журнала; кадры и таблицы целы.
    let report = verify_scene(&directory).expect("проверка");
    assert!(
        report
            .problems
            .iter()
            .all(|problem| matches!(problem, SceneProblem::JournalMissing { .. })),
        "{:?}",
        report.problems
    );
}

#[test]
fn a_stopped_scene_dropped_without_finish_still_gets_its_outcome_without_a_journal() {
    let rig = SceneRig::new("drop-stopped");
    let run = rig.prepare_ok("scene-drop-stopped");
    let directory = run.directory.clone();
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 4);
    wait_for("кадры записаны", || {
        run.scene.snapshot().main.frames_written == 4
    });

    let stopped = run.scene.stop(StopReason::ByUser).expect("остановлена");
    assert_eq!(stopped.ending(), &SceneEnding::Stopped);
    drop(stopped);
    rig.assert_no_leaked_leases();

    assert_eq!(
        completion_of(&directory),
        SceneCompletion::Ended {
            ending: SceneEnding::Stopped
        }
    );
    let reader = SceneReader::open(&directory).unwrap();
    assert_eq!(
        reader.journal_path().unwrap(),
        None,
        "журнала у сцены нет, и это записано"
    );
}

#[test]
fn the_stop_reason_reaches_the_manifest() {
    let backgrounded = {
        let rig = SceneRig::new("stop-background");
        let run = rig.prepare_ok("scene-background");
        rig.start_recording(&run, 1);
        rig.main.offer_settled(1 + 3);
        rig.stop_and_finish(run, StopReason::AppBackgrounded).ending
    };
    let by_user = {
        let rig = SceneRig::new("stop-user");
        let run = rig.prepare_ok("scene-user");
        rig.start_recording(&run, 1);
        rig.main.offer_settled(1 + 3);
        rig.stop_and_finish(run, StopReason::ByUser).ending
    };

    assert_eq!(by_user, SceneEnding::Stopped);
    assert_eq!(backgrounded, SceneEnding::AppBackgrounded);
    assert_ne!(by_user, backgrounded, "причины различимы");
}
