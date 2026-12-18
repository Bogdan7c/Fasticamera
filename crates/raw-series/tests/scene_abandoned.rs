//! Оборванная запись: писатель сцены брошен без `finish`, как убитое приложение.
//!
//! Правило из `scene::recovery`: поток читается до последнего ЦЕЛОГО кадра, всё дальше отбрасывается, и
//! отброшенное названо в `SceneReader::warnings()`. Каждый тест портит хвост брошенной сцены по-своему и
//! проверяет три вещи: сколько кадров читается, что байты и паспорта этих кадров верны, что названо.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod damage_support;
mod scene_support;

use std::sync::Arc;

use camera_contract::fixtures::camera_id;
use damage_support::*;
use raw_series::scene::{
    GapKind, SceneCompletion, SceneItem, ScenePlace, SceneProblem, SceneReadError, SceneReader, SceneStream,
    SceneVerifyWarning, SceneWarning, SegmentOpening, SensorLine, verify_scene,
};
use raw_series::{FrameIndex, InterruptionCause, Location};
use scene_support::sensors::gyro_as_samples;

/// Основная камера: кадры 0..=15, последний сегмент `main-0004` держит кадры 14 и 15.
const LAST_MAIN_FRAME: u64 = ABANDONED_MAIN_BEFORE_SWITCH + ABANDONED_MAIN_AFTER_SWITCH - 1;

fn open(scene: &AbandonedScene) -> SceneReader {
    SceneReader::open(&scene.path).expect("брошенная сцена читается")
}

fn main_frames(scene: &AbandonedScene, count: usize) -> Vec<ExpectedFrame> {
    scene.frames_of(SceneStream::Main).into_iter().take(count).collect()
}

fn tail_dropped(reader: &SceneReader) -> Vec<(ScenePlace, String)> {
    reader
        .warnings()
        .iter()
        .filter_map(|warning| match warning {
            SceneWarning::TailDropped { place, reason } => Some((place.clone(), reason.clone())),
            SceneWarning::UnfinishedLineDropped { .. } | SceneWarning::FileMissing { .. } => None,
        })
        .collect()
}

/// После обрыва сцена годной не числится, но кадры до обрыва не названы испорченными.
fn assert_only_abandonment_is_reported(scene: &AbandonedScene) {
    let report = verify_scene(&scene.path).expect("проверка брошенной сцены");
    assert_eq!(report.problems, vec![SceneProblem::AbandonedWithoutOutcome]);
    assert!(!report.is_usable());
    assert_eq!(report.completion, SceneCompletion::AbandonedWithoutOutcome);
    for stream in &report.streams {
        assert_eq!(
            stream.first_damaged_frame, None,
            "{}: кадры до обрыва названы испорченными",
            stream.stream
        );
    }
}

fn assert_whole_scene_but_main_cut_to(scene: &AbandonedScene, reader: &mut SceneReader, main_frames_left: usize) {
    assert_stream_matches(reader, SceneStream::Main, &main_frames(scene, main_frames_left));
    assert_stream_matches(reader, SceneStream::Secondary, &scene.frames_of(SceneStream::Secondary));
}

#[test]
fn dropped_writer_leaves_every_frame_readable_with_passports_gaps_and_numbers() {
    let scene = write_abandoned_scene("abandoned-whole", AbandonedTail::AfterLastFrame);
    let mut reader = open(&scene);
    assert_eq!(reader.completion(), &SceneCompletion::AbandonedWithoutOutcome);
    assert!(
        reader.warnings().is_empty(),
        "брошенная на границе записи ничего не отбрасывает: {:?}",
        reader.warnings()
    );
    assert_eq!(reader.streams(), vec![SceneStream::Main, SceneStream::Secondary]);
    assert_whole_scene_but_main_cut_to(&scene, &mut reader, 16);

    // Сегменты: разрез по размеру, смена объектива, вторая камера со своими сегментами.
    let main_segments: Vec<(u64, u64)> = reader
        .segments(SceneStream::Main)
        .expect("сегменты")
        .iter()
        .map(|facts| (facts.first_frame.0, facts.frames))
        .collect();
    assert_eq!(main_segments, vec![(0, 4), (4, 4), (8, 2), (10, 4), (14, 2)]);
    let secondary_segments: Vec<(u64, u64)> = reader
        .segments(SceneStream::Secondary)
        .expect("сегменты")
        .iter()
        .map(|facts| (facts.first_frame.0, facts.frames))
        .collect();
    assert_eq!(secondary_segments, vec![(0, 4), (4, 3)]);
    let openings: Vec<SegmentOpening> = reader
        .segments(SceneStream::Main)
        .expect("сегменты")
        .iter()
        .map(|facts| facts.opening.clone())
        .collect();
    assert_eq!(openings[1], SegmentOpening::FileSizeLimit);

    // Паспорт один на непрерывный поток (через разрезы по размеру) и другой после смены объектива.
    let first = reader.frame(SceneStream::Main, FrameIndex(0)).expect("кадр 0");
    let before_switch = reader.frame(SceneStream::Main, FrameIndex(9)).expect("кадр 9");
    let after_switch = reader.frame(SceneStream::Main, FrameIndex(10)).expect("кадр 10");
    assert!(Arc::ptr_eq(&first.passport.stream, &before_switch.passport.stream));
    assert!(!Arc::ptr_eq(&first.passport.stream, &after_switch.passport.stream));
    assert_eq!(after_switch.passport.stream.camera, camera_id("3"));
    // Смена объектива назвала кадры, выброшенные из очереди: они идут сразу за последним записанным кадром старой
    // камеры, а за ними — первый кадр новой. Пропуск явный, номера сходятся без дыр.
    let last_before = before_switch.passport.sequence.0;
    let SegmentOpening::StreamChanged {
        cause,
        frames_not_recorded_before: Some(unrecorded),
    } = &openings[3]
    else {
        panic!(
            "четвёртый сегмент открыт сменой потока с названным пропуском: {:?}",
            openings[3]
        );
    };
    assert_eq!(*cause, InterruptionCause::CameraSwitched);
    assert_eq!(unrecorded.count.get(), 2);
    assert_eq!(unrecorded.first_sequence.0, last_before + 1);
    assert_eq!(unrecorded.last_sequence.0, last_before + 2);
    assert_eq!(
        after_switch.passport.sequence.0,
        last_before + 3,
        "новая камера продолжает счёт после пропуска"
    );
}

#[test]
fn dropped_writer_timeline_shows_stream_changes_and_the_camera_loss_in_place_and_merges_streams_by_time() {
    let scene = write_abandoned_scene("abandoned-timeline", AbandonedTail::AfterLastFrame);
    let reader = open(&scene);
    let labels: Vec<String> = stream_timeline_items(&reader, SceneStream::Main)
        .iter()
        .map(|item| match item {
            SceneItem::StreamBegan(beginning) => {
                format!(
                    "поток с кадра {} ({})",
                    beginning.first_frame.0,
                    beginning.change.is_some()
                )
            }
            SceneItem::Gap(gap) => format!("дыра перед кадром {}: {:?}", gap.before.0, gap.kind),
            SceneItem::Frame(frame) => format!("кадр {}", frame.index.0),
        })
        .collect();
    let mut expected = vec!["поток с кадра 0 (false)".to_owned()];
    for frame in 0..=LAST_MAIN_FRAME {
        if frame == 5 {
            expected.push(format!("дыра перед кадром 5: {:?}", GapKind::CameraLost { frames: 1 }));
        }
        if frame == ABANDONED_MAIN_BEFORE_SWITCH {
            expected.push("поток с кадра 10 (true)".to_owned());
        }
        expected.push(format!("кадр {frame}"));
    }
    assert_eq!(labels, expected);

    // Обе камеры вместе: кадры идут по метке сенсора, при равных метках первой основная.
    let mut by_time = scene.frames.clone();
    by_time.sort_by_key(|frame| (frame.timestamp_nanos, frame.stream));
    let merged: Vec<(SceneStream, u64)> = reader
        .timeline()
        .map(|item| item.expect("лента"))
        .filter_map(|item| match item {
            SceneItem::Frame(frame) => Some((frame.stream, frame.index.0)),
            SceneItem::StreamBegan(_) | SceneItem::Gap(_) => None,
        })
        .collect();
    let expected_merged: Vec<(SceneStream, u64)> = by_time.iter().map(|frame| (frame.stream, frame.index)).collect();
    assert_eq!(merged, expected_merged);
}

#[test]
fn dropped_writer_keeps_every_gyro_sample_and_verify_names_only_the_missing_outcome() {
    let scene = write_abandoned_scene("abandoned-gyro", AbandonedTail::AfterLastFrame);
    let reader = open(&scene);
    let read: Vec<_> = reader
        .gyro_lines()
        .map(|line| match line.expect("строка гироскопа") {
            SensorLine::Sample(sample) => sample,
            SensorLine::Lost(loss) => panic!("потери нет в записи: {loss:?}"),
        })
        .collect();
    assert_eq!(read, gyro_as_samples(&scene.gyro));
    assert_only_abandonment_is_reported(&scene);
    let report = verify_scene(&scene.path).expect("проверка");
    assert_eq!(
        report.streams.iter().map(|stream| stream.frames).collect::<Vec<_>>(),
        vec![16, 7]
    );
}

// --- Оборванный хвост ---------------------------------------------------------------------------------

#[test]
fn torn_last_index_line_drops_exactly_that_frame_and_names_the_line() {
    let scene = write_abandoned_scene("abandoned-torn-index", AbandonedTail::AfterLastFrame);
    cut_tail(&scene.path.join("main-0004.frames.jsonl"), 10);
    let mut reader = open(&scene);
    assert_whole_scene_but_main_cut_to(&scene, &mut reader, 15);
    let dropped = tail_dropped(&reader);
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(
        dropped[0].0,
        ScenePlace {
            file: "main-0004.frames.jsonl".to_owned(),
            location: Location::Line(2)
        }
    );
    assert!(!dropped[0].1.is_empty(), "причина не названа");
    assert_only_abandonment_is_reported(&scene);
}

#[test]
fn index_line_without_frame_bytes_drops_the_frame_and_names_where_the_bytes_end() {
    // Файл кадров кончается: на границе кадров, посреди последнего кадра и совсем пустой (кадры 14 и 15 потеряны).
    for (keep_bytes, main_left, first_lost_offset) in [(192u64, 15usize, 192u64), (192 + 100, 15, 192), (0, 14, 0)] {
        let scene = write_abandoned_scene("abandoned-no-bytes", AbandonedTail::AfterLastFrame);
        truncate_to(&scene.path.join("main-0004.frames.bin"), keep_bytes);
        let mut reader = open(&scene);
        assert_whole_scene_but_main_cut_to(&scene, &mut reader, main_left);
        let dropped = tail_dropped(&reader);
        assert!(!dropped.is_empty(), "{keep_bytes}: отброшенное не названо");
        let last = dropped.last().expect("находка");
        assert_eq!(last.0.file, "main-0004.frames.bin", "{keep_bytes}");
        assert_eq!(last.0.location, Location::Offset(first_lost_offset), "{keep_bytes}");
        assert!(matches!(
            reader.frame(SceneStream::Main, FrameIndex(main_left as u64)),
            Err(SceneReadError::FrameOutOfRange { .. })
        ));
        assert_only_abandonment_is_reported(&scene);
    }
}

#[test]
fn corrupted_bytes_of_the_last_two_frames_read_up_to_the_last_whole_frame() {
    let scene = write_abandoned_scene("abandoned-two-bad", AbandonedTail::AfterLastFrame);
    let frames_file = scene.path.join("main-0004.frames.bin");
    flip_byte(&frames_file, 5, 0xFF);
    flip_byte(&frames_file, 192 + 5, 0xFF);
    let mut reader = open(&scene);
    assert_whole_scene_but_main_cut_to(&scene, &mut reader, 14);
    let dropped = tail_dropped(&reader);
    assert!(!dropped.is_empty());
    for (place, reason) in &dropped {
        assert_eq!(place.file, "main-0004.frames.bin");
        assert!(matches!(place.location, Location::Offset(0 | 192)), "{place:?}");
        assert!(!reason.is_empty());
    }
    assert_only_abandonment_is_reported(&scene);
}

#[test]
fn missing_middle_segment_cuts_the_stream_there_and_does_not_glue_frames_across_the_hole() {
    let scene = write_abandoned_scene("abandoned-no-middle", AbandonedTail::AfterLastFrame);
    for name in [
        "main-0001.segment.json",
        "main-0001.frames.bin",
        "main-0001.frames.jsonl",
    ] {
        std::fs::remove_file(scene.path.join(name)).expect("убрать файл сегмента");
    }
    let mut reader = open(&scene);
    assert_whole_scene_but_main_cut_to(&scene, &mut reader, 4);
    let dropped = tail_dropped(&reader);
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(
        dropped[0].0,
        ScenePlace {
            file: "main-0002.segment.json".to_owned(),
            location: Location::Whole
        }
    );
    assert!(
        dropped[0].1.contains("0001"),
        "причина не называет пропавший сегмент: {}",
        dropped[0].1
    );
    let main_items = stream_timeline_items(&reader, SceneStream::Main);
    assert_eq!(frame_indexes(&main_items), vec![0, 1, 2, 3]);
    assert_only_abandonment_is_reported(&scene);
}

#[test]
fn damaged_header_of_the_last_segment_drops_that_segment_only() {
    let scene = write_abandoned_scene("abandoned-bad-header", AbandonedTail::AfterLastFrame);
    let header = scene.path.join("main-0004.segment.json");
    flip_byte(&header, file_len(&header) / 2, 0x01);
    let mut reader = open(&scene);
    assert_whole_scene_but_main_cut_to(&scene, &mut reader, 14);
    let dropped = tail_dropped(&reader);
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(
        dropped[0].0,
        ScenePlace {
            file: "main-0004.segment.json".to_owned(),
            location: Location::Whole
        }
    );
    assert_only_abandonment_is_reported(&scene);
}

#[test]
fn last_segment_created_but_empty_loses_nothing() {
    let scene = write_abandoned_scene("abandoned-empty-last", AbandonedTail::EmptyLastSegment);
    assert!(
        scene.path.join("main-0005.segment.json").exists(),
        "сценарий не создал пустой сегмент"
    );
    let mut reader = open(&scene);
    assert!(reader.warnings().is_empty(), "{:?}", reader.warnings());
    assert_whole_scene_but_main_cut_to(&scene, &mut reader, 16);
    let last = reader
        .segments(SceneStream::Main)
        .expect("сегменты")
        .last()
        .map(|facts| facts.frames);
    assert_eq!(last, Some(0));
    assert_only_abandonment_is_reported(&scene);
}

#[test]
fn torn_last_gyro_line_is_dropped_and_named_and_earlier_samples_are_untouched() {
    let scene = write_abandoned_scene("abandoned-torn-gyro", AbandonedTail::AfterLastFrame);
    let gyro = scene.path.join("gyro.jsonl");
    let lines = scene.gyro.len() as u64;
    let (start, end) = line_span(&gyro, lines);
    // Срезаем семь последних байт, включая перевод строки: от строки остаётся длина без этих семи.
    cut_tail(&gyro, 7);
    let mut reader = open(&scene);
    assert_whole_scene_but_main_cut_to(&scene, &mut reader, 16);
    let kept: Vec<_> = reader
        .gyro_lines()
        .map(|line| match line.expect("строка") {
            SensorLine::Sample(sample) => sample,
            SensorLine::Lost(loss) => panic!("{loss:?}"),
        })
        .collect();
    assert_eq!(kept, gyro_as_samples(&scene.gyro[..scene.gyro.len() - 1]));
    assert_eq!(
        reader.warnings(),
        &[SceneWarning::UnfinishedLineDropped {
            file: "gyro.jsonl".to_owned(),
            bytes: end - start + 1 - 7
        }]
    );
    let report = verify_scene(&scene.path).expect("проверка");
    assert_eq!(report.problems, vec![SceneProblem::AbandonedWithoutOutcome]);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| matches!(warning, SceneVerifyWarning::Dropped(_)))
    );
}

#[test]
fn scene_without_any_sensor_files_still_reads_all_its_frames() {
    let scene = write_abandoned_scene("abandoned-no-sensors", AbandonedTail::AfterLastFrame);
    for name in ["gyro.jsonl", "gravity.jsonl", "audio.jsonl", "audio.pcm"] {
        std::fs::remove_file(scene.path.join(name)).expect("убрать файл датчика");
    }
    let mut reader = open(&scene);
    assert_whole_scene_but_main_cut_to(&scene, &mut reader, 16);
    assert_eq!(reader.gyro_lines().count(), 0);
    assert_eq!(reader.gravity_lines().count(), 0);
    assert!(reader.audio().is_none());
    assert_only_abandonment_is_reported(&scene);
}

#[test]
fn damaged_frame_in_the_middle_of_a_dropped_scene_is_found_by_verify_and_refused_by_the_reader() {
    // Читатель оборванной сцены сверяет только хвост сегмента; порчу в середине находит проверка и чтение кадра.
    let scene = write_abandoned_scene("abandoned-middle-bad", AbandonedTail::AfterLastFrame);
    flip_byte(&scene.path.join("main-0001.frames.bin"), 2 * 192 + 7, 0x08);
    let mut reader = open(&scene);
    let frame = reader
        .frame(SceneStream::Main, FrameIndex(6))
        .expect("строка кадра цела");
    let mut buffer = vec![0u8; frame_record_bytes() as usize];
    let error = frame
        .bytes
        .read_into(&mut buffer)
        .expect_err("испорченные байты не читаются");
    assert!(
        matches!(error, SceneReadError::FrameDamaged { frame, .. } if frame.0 == 6),
        "{error:?}"
    );
    let neighbour = reader.frame(SceneStream::Main, FrameIndex(7)).expect("кадр 7");
    neighbour.bytes.read_into(&mut buffer).expect("сосед цел");

    let report = verify_scene(&scene.path).expect("проверка");
    assert!(report.problems.contains(&SceneProblem::AbandonedWithoutOutcome));
    let damaged: Vec<_> = report
        .problems
        .iter()
        .filter_map(|problem| match problem {
            SceneProblem::FrameDamaged { frame, .. } => Some(frame.0),
            _ => None,
        })
        .collect();
    assert_eq!(damaged, vec![6]);
    let main = report
        .streams
        .iter()
        .find(|stream| stream.stream == SceneStream::Main)
        .expect("основной поток");
    assert_eq!(main.first_damaged_frame, Some(FrameIndex(6)));
}
