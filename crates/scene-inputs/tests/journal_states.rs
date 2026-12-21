//! Состояния входов журнала: схема 2, оборванная сцена, журнала нет, журнал не читается. Во всех, кроме «сцена не
//! открывается», кадры, датчики и снимки читаются, а о состоянии журнала сказано прямо.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod support;

use frame_journal::input_reader::InputReadError;
use raw_series::scene::SceneReadError;
use scene_inputs::{
    ConfigPart, JournalAbsence, JournalInputsState, JournalProblem, PlacementError, SceneClosure, SceneInputs,
    SceneStream, SealCheck, SensorKind, WarmUpBoundary,
};
use support::journal::record_scene_journal;
use support::{
    FRAME_COUNT, FRAME_STEP_NS, SCENE_ID, SceneFinish, TestDir, frame_bytes, frame_time, journal_file_name,
    sequence_of, write_scene,
};

/// Всё, что сцена обязана отдавать при любом состоянии журнала: кадры с их байтами, гироскоп, снимок настроек.
fn assert_frames_sensors_and_snapshot_are_readable(inputs: &mut SceneInputs) {
    assert_eq!(inputs.frame_count(SceneStream::Main).unwrap(), FRAME_COUNT);
    for index in [0_u64, 5, FRAME_COUNT - 1] {
        let frame = inputs
            .frame(SceneStream::Main, raw_series::FrameIndex(index))
            .expect("кадр читается");
        assert_eq!(frame.passport.sequence.0, sequence_of(index as i64));
        assert_eq!(frame.passport.sensor_timestamp.as_nanos(), frame_time(index as i64));
        let mut bytes = vec![0_u8; usize::try_from(frame.bytes.length()).unwrap()];
        frame.bytes.read_into(&mut bytes).expect("байты кадра целы");
        assert_eq!(bytes, frame_bytes(index as i64), "байты кадра {index}");
    }
    let gyro = inputs
        .sensor_with_kind(SensorKind::Gyroscope)
        .expect("гироскоп записан");
    let window = inputs
        .sensor_window(
            gyro,
            shell_contract::clock::BoottimeNanos::from_nanos(frame_time(0)),
            shell_contract::clock::BoottimeNanos::from_nanos(frame_time(0) + FRAME_STEP_NS),
        )
        .expect("окно гироскопа");
    assert!(!window.inside.is_empty(), "в интервале кадра есть отсчёты гироскопа");
    let settings = inputs
        .config_text(&ConfigPart::AppSettings)
        .expect("снимок читается")
        .expect("снимок есть");
    assert_eq!(settings.bytes, br#"{"video":{"fps":60}}"#);
}

#[test]
fn journal_of_schema_2_says_it_has_no_inputs_while_frames_sensors_and_snapshots_read_fine() {
    let dir = TestDir::new("states-schema2");
    let scene = dir.join("scene");
    // Настоящий писатель схему 2 уже не выдаёт, поэтому заголовок написан руками: так выглядел журнал до sim-05.
    let schema2 = "{\"k\":\"header\",\"schema\":2,\"mode\":\"scene\"}\n{\"k\":\"event\",\"event\":\"scene_started\",\"t\":5}\n{\"k\":\"footer\"}\n";
    write_scene(&scene, SceneFinish::ClosedWithJournal(schema2));

    let mut inputs = SceneInputs::open(&scene).expect("сцена открывается");
    match inputs.journal() {
        JournalInputsState::PredatesInputs { schema, file_check } => {
            assert_eq!(*schema, 2);
            assert_eq!(*file_check, SealCheck::Verified);
        }
        other => panic!("ждали «журнал старой схемы», получили {other:?}"),
    }
    assert!(matches!(inputs.placed_inputs(), Err(PlacementError::NoInputsInJournal)));
    assert_frames_sensors_and_snapshot_are_readable(&mut inputs);
}

#[test]
fn abandoned_scene_gives_inputs_and_says_the_files_are_not_sealed() {
    let work = TestDir::new("states-abandoned-source");
    let text = record_scene_journal(work.path());
    let dir = TestDir::new("states-abandoned");
    let scene = dir.join("scene");
    write_scene(&scene, SceneFinish::Abandoned { journal: Some(&text) });

    let mut inputs = SceneInputs::open(&scene).expect("оборванная сцена открывается");
    assert_eq!(inputs.brief().closure, SceneClosure::NotClosed);
    assert_eq!(
        inputs.brief().warm_up,
        WarmUpBoundary::Unknown {
            planned_nanos: Some(3_000_000_000)
        }
    );
    match inputs.journal() {
        JournalInputsState::Available(available) => {
            assert_eq!(
                available.file_check,
                SealCheck::NotSealedSceneUnclosed,
                "печати у оборванной сцены нет"
            );
            assert_eq!(available.schema, 3);
            assert!(available.lines.len() > 20);
        }
        other => panic!("ждали входы, получили {other:?}"),
    }
    let settings = inputs
        .config_text(&ConfigPart::AppSettings)
        .unwrap()
        .expect("снимок есть");
    assert_eq!(settings.check, SealCheck::NotSealedSceneUnclosed);
    // Разгон у оборванной сцены не размечен: кадрам фаза не названа, но места среди кадров читаются.
    let placed = inputs.placed_inputs().expect("входы размещаются");
    assert!(placed.iter().any(|input| matches!(
        input.placement,
        scene_inputs::InputPlacement::OnFrame { frame, .. } if frame.phase == scene_inputs::FramePhase::NotSplit
    )));
    assert_frames_sensors_and_snapshot_are_readable(&mut inputs);
}

#[test]
fn scene_closed_without_a_journal_names_the_reason_and_still_reads() {
    let dir = TestDir::new("states-no-journal");
    let scene = dir.join("scene");
    write_scene(&scene, SceneFinish::ClosedWithoutJournal);

    let mut inputs = SceneInputs::open(&scene).expect("сцена открывается");
    assert_eq!(
        inputs.journal_absence(),
        Some(&JournalAbsence::NotLinkedAtClosing {
            reason: "журнал выключен в настройках".to_owned()
        })
    );
    assert_eq!(inputs.brief().closure, SceneClosure::Closed);
    assert!(matches!(inputs.placed_inputs(), Err(PlacementError::NoInputsInJournal)));
    assert_frames_sensors_and_snapshot_are_readable(&mut inputs);
}

#[test]
fn abandoned_scene_without_a_journal_file_says_so() {
    let dir = TestDir::new("states-abandoned-no-journal");
    let scene = dir.join("scene");
    write_scene(&scene, SceneFinish::Abandoned { journal: None });

    let mut inputs = SceneInputs::open(&scene).expect("сцена открывается");
    assert_eq!(inputs.journal_absence(), Some(&JournalAbsence::NoFileInSceneDirectory));
    assert_frames_sensors_and_snapshot_are_readable(&mut inputs);
}

#[test]
fn two_journal_files_in_an_abandoned_scene_are_an_unreadable_journal_not_a_guess() {
    let work = TestDir::new("states-ambiguous-source");
    let text = record_scene_journal(work.path());
    let dir = TestDir::new("states-ambiguous");
    let scene = dir.join("scene");
    // Точного имени нет (у сцены другой номер), а подходящих файлов два: выбрать «наугад» нельзя.
    write_scene(&scene, SceneFinish::Abandoned { journal: None });
    std::fs::write(scene.join("a.journal.jsonl"), &text).unwrap();
    std::fs::write(scene.join("b.journal.jsonl"), &text).unwrap();

    let mut inputs = SceneInputs::open(&scene).expect("сцена открывается");
    match inputs.journal() {
        JournalInputsState::Unreadable(JournalProblem::Locating(SceneReadError::JournalAmbiguous { files })) => {
            assert_eq!(files, &["a.journal.jsonl", "b.journal.jsonl"]);
        }
        other => panic!("ждали «неоднозначно», получили {other:?}"),
    }
    assert!(matches!(inputs.placed_inputs(), Err(PlacementError::NoInputsInJournal)));
    assert_frames_sensors_and_snapshot_are_readable(&mut inputs);
}

#[test]
fn a_journal_changed_after_closing_fails_the_seal_and_is_unreadable() {
    let work = TestDir::new("states-seal-source");
    let text = record_scene_journal(work.path());
    let dir = TestDir::new("states-seal");
    let scene = dir.join("scene");
    write_scene(&scene, SceneFinish::ClosedWithJournal(&text));
    // Байт подменён после закрытия, длина та же: отличить может только печать.
    let file = scene.join(journal_file_name());
    let mut bytes = std::fs::read(&file).unwrap();
    let last = bytes.len() / 2;
    bytes[last] ^= 0x01;
    std::fs::write(&file, bytes).unwrap();

    let inputs = SceneInputs::open(&scene).expect("сцена открывается");
    assert!(
        matches!(
            inputs.journal(),
            JournalInputsState::Unreadable(JournalProblem::Locating(SceneReadError::Damaged { .. }))
        ),
        "{:?}",
        inputs.journal()
    );
}

#[test]
fn a_file_that_is_not_a_journal_and_a_broken_input_line_are_unreadable_with_a_reason() {
    for (label, journal_text, expect_not_a_journal) in [
        (
            "states-not-a-journal",
            "{\"k\":\"header\"}\n{\"k\":\"footer\"}\n".to_owned(),
            true,
        ),
        (
            "states-bad-input-line",
            "{\"k\":\"header\",\"schema\":3}\n{\"k\":\"camera_frame\",\"t\":1,\"n\":1,\"seq\":\"не число\"}\n{\"k\":\"footer\"}\n".to_owned(),
            false,
        ),
    ] {
        let dir = TestDir::new(label);
        let scene = dir.join("scene");
        write_scene(&scene, SceneFinish::ClosedWithJournal(&journal_text));
        let inputs = SceneInputs::open(&scene).expect("сцена открывается");
        match (inputs.journal(), expect_not_a_journal) {
            (JournalInputsState::Unreadable(JournalProblem::Reading(InputReadError::NotAJournal { .. })), true) => {}
            (
                JournalInputsState::Unreadable(JournalProblem::Reading(InputReadError::BadInputLine {
                    line_number,
                    kind,
                    ..
                })),
                false,
            ) => {
                assert_eq!((*line_number, kind.as_str()), (2, "camera_frame"));
            }
            (other, _) => panic!("{label}: получили {other:?}"),
        }
    }
}

#[test]
fn a_directory_without_a_scene_does_not_open() {
    let dir = TestDir::new("states-not-a-scene");
    assert!(SceneInputs::open(dir.path()).is_err());
    assert!(SceneInputs::open(&dir.join("нет-такого-каталога")).is_err());
}

#[test]
fn scene_facts_for_the_port_name_the_scene_the_build_and_where_the_warm_up_ends() {
    let work = TestDir::new("states-facts-source");
    let text = record_scene_journal(work.path());
    let dir = TestDir::new("states-facts");
    let scene = dir.join("scene");
    write_scene(&scene, SceneFinish::ClosedWithJournal(&text));

    let inputs = SceneInputs::open(&scene).expect("сцена открывается");
    let brief = inputs.brief();
    assert_eq!(brief.scene_id, SCENE_ID);
    assert_eq!(brief.format_version, 2);
    assert_eq!(brief.build_revision.as_deref(), Some("abc123"));
    assert_eq!(brief.closure, SceneClosure::Closed);
    assert_eq!(brief.streams, [SceneStream::Main]);
    assert!(brief.described_cameras.is_empty());
    match brief.warm_up {
        WarmUpBoundary::EndsAt {
            planned_nanos,
            first_useful_frame,
        } => {
            assert_eq!(planned_nanos, 3_000_000_000);
            assert_eq!(first_useful_frame.sequence.0, sequence_of(4));
            assert_eq!(first_useful_frame.sensor_timestamp.as_nanos(), frame_time(4));
        }
        other => panic!("ждали конец разгона, получили {other:?}"),
    }
    assert_eq!(inputs.config_parts(), [ConfigPart::AppSettings]);
}
