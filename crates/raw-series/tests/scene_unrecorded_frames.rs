//! Кадры, выброшенные рекордером при смене потока, — явный пропуск (инвариант «пропуски явные»).
//!
//! Смена объектива не конец сцены, но кадры, лежавшие в очереди рекордера, выбрасываются. Заголовок нового сегмента
//! называет их (`opening.frames_not_recorded_before`), лента читателя показывает пропуск при начале потока, а
//! проверка сверяет номера с соседними сегментами.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod scene_support;

use std::num::NonZeroU64;

use camera_contract::frame_passport::FrameSequence;
use common::*;
use raw_series::InterruptionCause;
use raw_series::scene::{
    FramesNotRecorded, InvalidFramesNotRecorded, SceneItem, SceneProblem, SceneWriteError, SceneWriter, SegmentOpening,
    verify_scene,
};
use scene_support::*;

/// Пропуск из `count` кадров с номерами `first..first+count`.
fn unrecorded(first: u64, count: u64) -> FramesNotRecorded {
    FramesNotRecorded::new(
        NonZeroU64::new(count).expect("кадры есть"),
        FrameSequence(first),
        FrameSequence(first + count - 1),
    )
    .expect("описание годится")
}

/// Основная камера «2»: кадры 0..4, смена на камеру «3» с пропуском кадров 4..6, затем кадры 6..9.
fn write_scene_with_dropped_frames(directory: &std::path::Path, dropped: FramesNotRecorded) -> SceneWriter {
    let mut writer = open_main(directory);
    write_plain(&mut writer, MAIN, 0..4);
    writer
        .change_stream_after_unrecorded_frames(MAIN, camera_source("3"), InterruptionCause::CameraSwitched, dropped)
        .expect("смена потока");
    write_plain(&mut writer, MAIN, 6..9);
    writer
}

#[test]
fn dropped_frames_are_named_in_the_new_segment_the_manifest_and_the_timeline() {
    let dir = TestDir::new("unrecorded-roundtrip");
    let scene = dir.path().join("scene");
    let dropped = unrecorded(4, 2);
    let writer = write_scene_with_dropped_frames(&scene, dropped);
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let openings: Vec<SegmentOpening> = reader
        .segments(MAIN)
        .expect("сегменты")
        .iter()
        .map(|facts| facts.opening.clone())
        .collect();
    assert_eq!(
        openings,
        [
            SegmentOpening::StreamOpened,
            SegmentOpening::StreamChanged {
                cause: InterruptionCause::CameraSwitched,
                frames_not_recorded_before: Some(dropped),
            }
        ],
        "манифест называет пропуск у сегмента, открытого сменой"
    );
    let header_text = std::fs::read_to_string(scene.join("main-0001.segment.json")).expect("заголовок");
    assert!(
        header_text.contains("\"frames_not_recorded_before\""),
        "заголовок сегмента несёт пропуск сам: {header_text}"
    );

    let began: Vec<_> = timeline_items(&reader)
        .into_iter()
        .filter_map(|item| match item {
            SceneItem::StreamBegan(beginning) => {
                Some((beginning.change.is_some(), beginning.frames_not_recorded_before))
            }
            SceneItem::Gap(_) | SceneItem::Frame(_) => None,
        })
        .collect();
    assert_eq!(
        began,
        [(false, None), (true, Some(dropped))],
        "лента: первый поток без пропуска, смена — с названным"
    );

    let report = verify_scene(&scene).expect("проверка");
    assert!(report.is_usable(), "{:?}", report.problems);
    assert!(
        report.problems.is_empty(),
        "дыра в номерах объяснена: {:?}",
        report.problems
    );
}

#[test]
fn change_without_dropped_frames_names_nothing() {
    let dir = TestDir::new("unrecorded-none");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..3);
    writer
        .change_stream(MAIN, camera_source("3"), InterruptionCause::StreamRestarted)
        .expect("смена");
    write_plain(&mut writer, MAIN, 3..6);
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let facts = reader.segments(MAIN).expect("сегменты");
    assert_eq!(
        facts[1].opening,
        SegmentOpening::StreamChanged {
            cause: InterruptionCause::StreamRestarted,
            frames_not_recorded_before: None,
        }
    );
    assert!(verify_scene(&scene).expect("проверка").problems.is_empty());
}

#[test]
fn contradictory_description_is_refused_before_anything_is_written_and_the_writer_stays_usable() {
    let dir = TestDir::new("unrecorded-refused");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..4);
    let files_before = snapshot(&scene);

    // Кадров больше, чем номеров между первым и последним.
    let too_many = FramesNotRecorded {
        count: NonZeroU64::new(5).expect("5"),
        first_sequence: FrameSequence(4),
        last_sequence: FrameSequence(5),
    };
    // Номера не по порядку.
    let backwards = FramesNotRecorded {
        count: NonZeroU64::MIN,
        first_sequence: FrameSequence(9),
        last_sequence: FrameSequence(4),
    };
    for broken in [too_many, backwards] {
        let error = writer
            .change_stream_after_unrecorded_frames(MAIN, camera_source("3"), InterruptionCause::CameraSwitched, broken)
            .expect_err("противоречивое описание отвергнуто");
        assert!(
            matches!(error, SceneWriteError::InvalidUnrecordedFrames(_)),
            "{error:?}"
        );
    }
    assert_eq!(snapshot(&scene), files_before, "отказ не оставил следов в каталоге");

    // Писатель не отравлен: правильная смена и запись проходят.
    writer
        .change_stream_after_unrecorded_frames(
            MAIN,
            camera_source("3"),
            InterruptionCause::CameraSwitched,
            unrecorded(4, 2),
        )
        .expect("верная смена");
    write_plain(&mut writer, MAIN, 6..8);
    finish_stopped(writer, &scene);
    assert!(verify_scene(&scene).expect("проверка").problems.is_empty());
}

#[test]
fn description_rules_name_the_exact_contradiction() {
    assert_eq!(
        FramesNotRecorded::new(NonZeroU64::MIN, FrameSequence(5), FrameSequence(4)),
        Err(InvalidFramesNotRecorded::FirstAfterLast {
            first: FrameSequence(5),
            last: FrameSequence(4)
        })
    );
    assert_eq!(
        FramesNotRecorded::new(NonZeroU64::new(3).expect("3"), FrameSequence(5), FrameSequence(6)),
        Err(InvalidFramesNotRecorded::CountExceedsSpan {
            count: 3,
            first: FrameSequence(5),
            last: FrameSequence(6),
            span: 2
        })
    );
    // Меньше номеров, чем размах, — допустимо в формате; больше — нет. Один кадр с одним номером — граница.
    assert!(FramesNotRecorded::new(NonZeroU64::MIN, FrameSequence(5), FrameSequence(5)).is_ok());
    assert!(FramesNotRecorded::new(NonZeroU64::MIN, FrameSequence(5), FrameSequence(9)).is_ok());
}

#[test]
fn two_interruptions_before_the_first_new_frame_add_up() {
    let first = unrecorded(10, 3);
    let second = unrecorded(20, 2);
    let merged = first.followed_by(second);
    assert_eq!(merged.count.get(), 5, "числа складываются");
    assert_eq!(
        (merged.first_sequence.0, merged.last_sequence.0),
        (10, 21),
        "границы крайние"
    );
    assert!(merged.check().is_ok());
}

#[test]
fn verify_names_a_dropped_range_that_overlaps_recorded_frames() {
    // Названы кадры 2 и 3, а они записаны в прошлом сегменте: пропуск назван неверно.
    let dir = TestDir::new("unrecorded-overlap");
    let scene = dir.path().join("scene");
    let writer = write_scene_with_dropped_frames(&scene, unrecorded(2, 2));
    finish_stopped(writer, &scene);

    let report = verify_scene(&scene).expect("проверка читает");
    let disagreements: Vec<&SceneProblem> = report
        .problems
        .iter()
        .filter(|problem| matches!(problem, SceneProblem::Disagreement { .. }))
        .collect();
    assert_eq!(disagreements.len(), 1, "{:?}", report.problems);
    assert!(
        format!("{:?}", disagreements[0]).contains("main-0001.segment.json"),
        "названо место: {:?}",
        disagreements[0]
    );
    assert!(!report.is_usable(), "сцене с неверным пропуском верить нельзя");
}

#[test]
fn verify_names_a_dropped_range_that_reaches_the_first_new_frame() {
    // Названы кадры 5 и 6, а новая камера записала 6 первым: номера пересеклись с записанным.
    let dir = TestDir::new("unrecorded-reaches-new");
    let scene = dir.path().join("scene");
    let writer = write_scene_with_dropped_frames(&scene, unrecorded(5, 2));
    finish_stopped(writer, &scene);

    let report = verify_scene(&scene).expect("проверка читает");
    assert!(
        report
            .problems
            .iter()
            .any(|problem| matches!(problem, SceneProblem::Disagreement { .. })),
        "{:?}",
        report.problems
    );
}

#[test]
fn clipping_keeps_only_the_frames_from_the_scene_boundary() {
    let dropped = unrecorded(10, 5); // номера 10..=14
    assert_eq!(
        dropped.clipped_from(FrameSequence(5)),
        Some(dropped),
        "граница раньше: пропуск целиком"
    );
    assert_eq!(
        dropped.clipped_from(FrameSequence(10)),
        Some(dropped),
        "граница на первом: целиком"
    );
    assert_eq!(
        dropped.clipped_from(FrameSequence(12)),
        Some(unrecorded(12, 3)),
        "граница внутри: остаток от границы до последнего"
    );
    assert_eq!(
        dropped.clipped_from(FrameSequence(14)),
        Some(unrecorded(14, 1)),
        "остался один кадр"
    );
    assert_eq!(
        dropped.clipped_from(FrameSequence(15)),
        None,
        "граница после пропуска: к сцене он не относится"
    );
}

#[test]
fn a_gap_is_clipped_before_the_lost_frame_the_scene_ends_on() {
    let gap = |count: u64, first: u64, last: u64| {
        FramesNotRecorded::new(
            std::num::NonZeroU64::new(count).expect("не ноль"),
            FrameSequence(first),
            FrameSequence(last),
        )
        .expect("пропуск")
    };
    let dropped = gap(5, 10, 14);

    assert_eq!(
        dropped.clipped_before(FrameSequence(20)),
        Some(dropped),
        "весь раньше потери"
    );
    assert_eq!(
        dropped.clipped_before(FrameSequence(15)),
        Some(dropped),
        "потерян сразу следующий"
    );
    assert_eq!(
        dropped.clipped_before(FrameSequence(12)),
        Some(gap(2, 10, 11)),
        "сам потерянный не входит"
    );
    assert_eq!(dropped.clipped_before(FrameSequence(10)), None);
    assert_eq!(dropped.clipped_before(FrameSequence(0)), None);
    // Номеров больше, чем кадров (сосед не дождался ответа камеры): число кадров не растёт.
    assert_eq!(gap(2, 10, 14).clipped_before(FrameSequence(14)), Some(gap(2, 10, 13)));
}
