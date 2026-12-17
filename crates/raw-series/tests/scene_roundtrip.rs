//! Сцена, записанная и прочитанная обратно: байты и ответы камеры, сегменты и паспорта, лента с дырами и
//! двумя потоками, поиск кадра. Ожидания выведены вручную из сценария, а не списаны с генератора.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod scene_support;

use std::sync::Arc;

use camera_contract::fixtures::camera_id;
use camera_contract::flash::FlashShotId;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::three_a::RequestOrigin;
use common::*;
use raw_series::scene::synthetic::{SyntheticFrameLayout, SyntheticScenePlan, write_synthetic_scene};
use raw_series::scene::{
    CameraLossBefore, FrameQuery, SceneCompletion, SceneEnding, SceneFrameOutcome, SceneReadError, SceneReader,
    SceneWriter, verify_scene,
};
use raw_series::{CameraLostFrames, FrameIndex, InterruptionCause};
use scene_support::*;

/// Синтетическая сцена «всё сразу» и читатель над ней.
fn everything() -> (TestDir, raw_series::scene::synthetic::SyntheticTruth, SceneReader) {
    let dir = TestDir::new("scene-everything");
    let plan = SyntheticScenePlan::everything(scene_id("everything"));
    let truth = write_synthetic_scene(&dir.path().join("scene"), &plan).expect("записать");
    let reader = open_reader(&dir.path().join("scene"));
    (dir, truth, reader)
}

/// Номер кадра камеры у кадра основной камеры синтетической сцены (выведено из сценария).
fn everything_main_sequence(index: u64) -> u64 {
    match index {
        0..=11 => 100 + index,
        12..=18 => index + 102,
        _ => index + 107,
    }
}

#[test]
fn everything_scene_returns_every_frame_with_same_header_and_pixels() {
    let (_dir, truth, mut reader) = everything();
    let layout = SyntheticFrameLayout::SMALL;
    // По сценарию: основная камера 26 кадров, вторая 11.
    assert_eq!(truth.frames_of(MAIN).len(), 26);
    assert_eq!(truth.frames_of(SECONDARY).len(), 11);
    assert_eq!(reader.frame_count(MAIN).unwrap(), 26);
    assert_eq!(reader.frame_count(SECONDARY).unwrap(), 11);
    for stream in [MAIN, SECONDARY] {
        for (index, written) in truth.frames_of(stream).into_iter().enumerate() {
            let frame = reader.frame(stream, FrameIndex(index as u64)).unwrap();
            assert_eq!(frame.index, FrameIndex(index as u64));
            assert_eq!(frame.passport.sequence, written.header.frame.sequence);
            assert_eq!(frame.passport.sensor_timestamp, written.header.frame.sensor_timestamp);
            assert_eq!(
                frame.passport.capture, written.header.frame.capture,
                "ответ камеры {stream} #{index}"
            );
            assert_eq!(frame.camera_loss_before, written.header.camera_loss_before);
            assert_eq!(frame.bytes.length(), layout.frame_length());
            let mut bytes = vec![0u8; layout.frame_length() as usize];
            frame.bytes.read_into(&mut bytes).unwrap();
            assert_eq!(
                bytes,
                layout.frame_bytes(stream, written.header.frame.sequence),
                "байты {stream} #{index}"
            );
        }
    }
    // Номера кадров камеры совпадают с выведенными по сценарию.
    for index in 0..26 {
        let frame = reader.frame(MAIN, FrameIndex(index)).unwrap();
        assert_eq!(frame.passport.sequence, FrameSequence(everything_main_sequence(index)));
    }
}

#[test]
fn everything_scene_segments_and_counters_follow_the_plan() {
    let (dir, truth, reader) = everything();
    // По сценарию: файл на 6 кадров, смена камеры на кадре 12, пауза перед кадром 19 (основная) и 4 (вторая).
    assert_eq!(
        segments_shape(&reader, MAIN),
        [
            ("opened", 0, 6),
            ("size-limit", 6, 6),
            ("changed", 12, 6),
            ("size-limit", 18, 1),
            ("resumed", 19, 6),
            ("size-limit", 25, 1),
        ]
    );
    assert_eq!(
        segments_shape(&reader, SECONDARY),
        [("opened", 0, 4), ("resumed", 4, 6), ("size-limit", 10, 1)]
    );
    let runs: Vec<u32> = reader.segments(MAIN).unwrap().iter().map(|facts| facts.run).collect();
    assert_eq!(
        runs,
        [0, 0, 1, 1, 1, 1],
        "разрез по размеру не меняет номер непрерывного потока"
    );

    let counters = truth.summary.counters;
    assert_eq!(counters.written, 37);
    assert_eq!(counters.camera_lost_frames, 1);
    assert_eq!(
        counters.frames_file_bytes,
        37 * SyntheticFrameLayout::SMALL.frame_length()
    );
    assert_eq!(truth.summary.ending, SceneEnding::Stopped);
    assert_eq!(reader.facts().camera_lost_frames, CameraLostFrames::Counted(1));
    assert_eq!(
        reader.completion(),
        &SceneCompletion::Ended {
            ending: SceneEnding::Stopped
        }
    );
    assert!(verify_scene(&dir.path().join("scene")).unwrap().is_usable());
}

#[test]
fn everything_scene_main_timeline_has_events_exactly_where_the_plan_puts_them() {
    let (_dir, _truth, reader) = everything();
    let mut expected = Vec::new();
    for index in 0..26u64 {
        match index {
            0 => expected.push(began(MAIN, 0, false)),
            8 => expected.push(camera_gap(MAIN, 8, 1)),
            12 => expected.push(began(MAIN, 12, true)),
            19 => expected.push(paused_gap(MAIN, 19)),
            _ => {}
        }
        expected.push(framed(MAIN, index, everything_main_sequence(index)));
    }
    assert_eq!(without_pause_times(stream_brief(&reader, MAIN)), expected);
}

#[test]
fn flash_frame_reports_its_origin_and_frame_without_answer_reports_none() {
    let (_dir, _truth, mut reader) = everything();
    // По сценарию: вспышка снята кадром 10 основной камеры, кадр 11 остался без ответа камеры.
    let origin_of = |reader: &mut SceneReader, stream, index| reader.frame(stream, FrameIndex(index)).unwrap().origin();
    assert_eq!(
        origin_of(&mut reader, MAIN, 10),
        Some(RequestOrigin::FlashStill { shot: FlashShotId(7) })
    );
    assert_eq!(origin_of(&mut reader, MAIN, 11), None);
    for index in (0..26).filter(|index| ![10, 11].contains(index)) {
        assert_eq!(origin_of(&mut reader, MAIN, index), Some(RequestOrigin::Repeating));
    }
    for index in 0..11 {
        assert_eq!(origin_of(&mut reader, SECONDARY, index), Some(RequestOrigin::Repeating));
    }
}

#[test]
fn staged_path_and_direct_write_produce_identical_files() {
    let dir = TestDir::new("scene-staged-vs-direct");
    let (direct, staged) = (dir.path().join("direct"), dir.path().join("staged"));
    write_six_frames(&direct, false);
    write_six_frames(&staged, true);
    let direct_files = snapshot(&direct);
    assert_eq!(direct_files, snapshot(&staged), "файлы сцены различаются");
    assert_eq!(direct_files["main-0000.frames.bin"].len() as u64, 6 * frame_len());
    let mut reader = open_reader(&staged);
    for sequence in 0..6 {
        assert_eq!(read_frame_bytes(&mut reader, MAIN, sequence), pixels(MAIN, sequence));
    }
}

#[test]
fn cell_taken_before_size_cut_and_pause_stays_valid_after_them() {
    let dir = TestDir::new("scene-cell-survives");
    let scene = dir.path().join("scene");
    let mut writer = SceneWriter::create(&scene, start_with_limits(u64::MAX, frame_len() * 2)).unwrap();
    writer.open_stream(MAIN, camera_source("2")).unwrap();
    // Подготовщик взят один раз, до разреза и до паузы.
    let stager = writer.frame_stager(MAIN).unwrap();
    let mut cell = stager.new_cell();
    let mut put = |writer: &mut SceneWriter, sequence: u64| {
        stager.stage_frame(&pixels(MAIN, sequence), &mut cell).unwrap();
        let outcome = writer
            .write_staged_frame(MAIN, plain_header(sequence), &cell)
            .expect("ячейка годится");
        assert_eq!(outcome, SceneFrameOutcome::Written(FrameIndex(sequence)));
    };
    (0..3).for_each(|sequence| put(&mut writer, sequence));
    pause_resume(&mut writer, time_of(2) + 1, time_of(3));
    (3..6).for_each(|sequence| put(&mut writer, sequence));
    finish_stopped(writer, &scene);

    let mut reader = open_reader(&scene);
    assert_eq!(
        segments_shape(&reader, MAIN),
        [
            ("opened", 0, 2),
            ("size-limit", 2, 1),
            ("resumed", 3, 2),
            ("size-limit", 5, 1)
        ]
    );
    for sequence in 0..6 {
        assert_eq!(read_frame_bytes(&mut reader, MAIN, sequence), pixels(MAIN, sequence));
    }
}

#[test]
fn stream_change_gives_two_segments_with_different_passports_and_continuous_frames() {
    let dir = TestDir::new("scene-stream-change");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..3);
    writer
        .change_stream(MAIN, camera_source("3"), InterruptionCause::CameraSwitched)
        .unwrap();
    write_plain(&mut writer, MAIN, 10..13);
    finish_stopped(writer, &scene);

    let mut reader = open_reader(&scene);
    assert_eq!(segments_shape(&reader, MAIN), [("opened", 0, 3), ("changed", 3, 3)]);
    let before = reader.frame(MAIN, FrameIndex(2)).unwrap();
    let after = reader.frame(MAIN, FrameIndex(3)).unwrap();
    assert_eq!(before.passport.stream.camera, camera_id("2"));
    assert_eq!(after.passport.stream.camera, camera_id("3"));
    assert!(!Arc::ptr_eq(&before.passport.stream, &after.passport.stream));
    // Номера и байты читаются подряд через границу.
    for (index, sequence) in [0, 1, 2, 10, 11, 12].into_iter().enumerate() {
        let index = index as u64;
        let passport = reader.frame(MAIN, FrameIndex(index)).unwrap().passport;
        assert_eq!(passport.sequence, FrameSequence(sequence));
        assert_eq!(read_frame_bytes(&mut reader, MAIN, index), pixels(MAIN, sequence));
    }
    let expected = vec![
        began(MAIN, 0, false),
        framed(MAIN, 0, 0),
        framed(MAIN, 1, 1),
        framed(MAIN, 2, 2),
        began(MAIN, 3, true),
        framed(MAIN, 3, 10),
        framed(MAIN, 4, 11),
        framed(MAIN, 5, 12),
    ];
    assert_eq!(timeline_brief(&reader), expected);
}

#[test]
fn size_cut_and_pause_keep_the_passport_arc_and_stream_change_replaces_it() {
    let dir = TestDir::new("scene-passport-arc");
    let scene = dir.path().join("scene");
    let mut writer = SceneWriter::create(&scene, start_with_limits(u64::MAX, frame_len() * 2)).unwrap();
    writer.open_stream(MAIN, camera_source("2")).unwrap();
    // Пять кадров: три файла (2 + 2 + 1), потом пауза, потом смена потока на ТАКОЙ ЖЕ паспорт.
    let sequences = [0u64, 1, 2, 3, 4, 8, 9, 20, 21];
    let write = |writer: &mut SceneWriter, range: std::ops::Range<usize>| {
        sequences[range].iter().for_each(|&sequence| {
            write_ok(writer, MAIN, plain_header(sequence));
        });
    };
    write(&mut writer, 0..5);
    pause_resume(&mut writer, time_of(4) + 1, time_of(8));
    write(&mut writer, 5..7);
    writer
        .change_stream(MAIN, camera_source("2"), InterruptionCause::StreamRestarted)
        .unwrap();
    write(&mut writer, 7..9);
    finish_stopped(writer, &scene);

    let mut reader = open_reader(&scene);
    let by_reader: Vec<_> = (0..9)
        .map(|index| reader.frame(MAIN, FrameIndex(index)).unwrap().passport.stream)
        .collect();
    let by_timeline: Vec<_> = timeline_items(&reader)
        .into_iter()
        .filter_map(|item| match item {
            raw_series::scene::SceneItem::Frame(frame) => Some(frame.passport.stream),
            _ => None,
        })
        .collect();
    for passports in [by_reader, by_timeline] {
        assert!(
            passports[..7]
                .iter()
                .all(|passport| Arc::ptr_eq(passport, &passports[0]))
        );
        assert!(Arc::ptr_eq(&passports[7], &passports[8]));
        assert!(
            !Arc::ptr_eq(&passports[6], &passports[7]),
            "после change_stream — другой Arc"
        );
        assert_eq!(*passports[6], *passports[7], "содержимое то же, различается только Arc");
    }
    // В ленте нет ни следа разреза по размеру: только начало, пауза и смена потока.
    let expected_events = vec![began(MAIN, 0, false), paused_gap(MAIN, 5), began(MAIN, 7, true)];
    let events: Vec<Brief> = events_only(without_pause_times(timeline_brief(&reader)));
    assert_eq!(events, expected_events);
}

#[test]
fn two_streams_read_on_shared_clock_main_first_on_ties_and_events_stay_attached() {
    let dir = TestDir::new("scene-two-streams");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    writer.open_stream(SECONDARY, camera_source("1")).unwrap();
    let repeating = Some(RequestOrigin::Repeating);
    // Вторая камера записана целиком раньше основной: порядок записи на ленту не влияет.
    for (sequence, time) in [150, 200, 250, 350, 450].into_iter().enumerate() {
        let header = header_at(sequence as u64, ms(time), repeating, CameraLossBefore::OnPace);
        write_ok(&mut writer, SECONDARY, header);
    }
    for (sequence, time) in [100, 200, 300, 400, 500].into_iter().enumerate() {
        let loss = if time == 400 { lost(1) } else { CameraLossBefore::OnPace };
        write_ok(&mut writer, MAIN, header_at(sequence as u64, ms(time), repeating, loss));
    }
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let frame = framed;
    let expected = vec![
        began(MAIN, 0, false),
        frame(MAIN, 0, 0), // 100
        began(SECONDARY, 0, false),
        frame(SECONDARY, 0, 0), // 150
        frame(MAIN, 1, 1),      // 200
        frame(SECONDARY, 1, 1), // 200: при равных метках основная первой
        frame(SECONDARY, 2, 2), // 250
        frame(MAIN, 2, 2),      // 300
        frame(SECONDARY, 3, 3), // 350: дыра основной не должна вклиниться раньше этого кадра
        camera_gap(MAIN, 3, 1),
        frame(MAIN, 3, 3),      // 400
        frame(SECONDARY, 4, 4), // 450
        frame(MAIN, 4, 4),      // 500
    ];
    assert_eq!(timeline_brief(&reader), expected);
    let secondary_only = stream_brief(&reader, SECONDARY);
    assert_eq!(secondary_only.len(), 6, "начало потока и пять кадров");
    assert!(
        secondary_only
            .iter()
            .all(|item| !matches!(item, Brief::Frame { stream: MAIN, .. }))
    );
}

#[test]
fn camera_loss_is_a_gap_right_before_its_frame_and_neighbours_stay() {
    let dir = TestDir::new("scene-camera-loss");
    let scene = dir.path().join("scene");
    write_with_losses(&scene, &[(1, 1), (4, 3)]);
    let mut reader = open_reader(&scene);
    let mut expected = Vec::new();
    expected.push(began(MAIN, 0, false));
    for index in 0..6u64 {
        match index {
            1 => expected.push(camera_gap(MAIN, 1, 1)),
            4 => expected.push(camera_gap(MAIN, 4, 3)),
            _ => {}
        }
        expected.push(framed(MAIN, index, index));
    }
    assert_eq!(timeline_brief(&reader), expected);
    assert_eq!(reader.facts().camera_lost_frames, CameraLostFrames::Counted(4));
    assert_eq!(
        reader
            .frame(MAIN, FrameIndex(4))
            .unwrap()
            .camera_loss_before
            .lost_frames(),
        3
    );
    assert_eq!(
        reader.frame(MAIN, FrameIndex(3)).unwrap().camera_loss_before,
        CameraLossBefore::OnPace
    );
    for index in 0..6 {
        assert_eq!(read_frame_bytes(&mut reader, MAIN, index), pixels(MAIN, index));
    }
    let report = verify_scene(&scene).unwrap();
    assert!(report.is_usable(), "{:?}", report.problems);
}

#[test]
fn loss_before_first_frame_after_pause_and_stream_change_is_visible_only_in_the_line() {
    let dir = TestDir::new("scene-loss-at-boundary");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..3);
    pause_resume(&mut writer, time_of(2) + 1, time_of(8));
    write_lossy(&mut writer, 8, time_of(8), lost(3));
    write_ok(&mut writer, MAIN, plain_header(9));
    writer
        .change_stream(MAIN, camera_source("3"), InterruptionCause::CameraSwitched)
        .unwrap();
    write_lossy(&mut writer, 14, time_of(14), lost(4));
    write_ok(&mut writer, MAIN, plain_header(15));
    let counters = writer.counters();
    finish_stopped(writer, &scene);

    assert_eq!(
        counters.camera_lost_frames, 0,
        "дыра до начала записи к сцене не относится"
    );
    let mut reader = open_reader(&scene);
    assert_eq!(reader.facts().camera_lost_frames, CameraLostFrames::Counted(0));
    let events: Vec<Brief> = events_only(without_pause_times(timeline_brief(&reader)));
    assert_eq!(
        events,
        [began(MAIN, 0, false), paused_gap(MAIN, 3), began(MAIN, 5, true),],
        "потерь камерой в ленте нет"
    );
    assert_eq!(reader.frame(MAIN, FrameIndex(3)).unwrap().camera_loss_before, lost(3));
    assert_eq!(reader.frame(MAIN, FrameIndex(5)).unwrap().camera_loss_before, lost(4));
    let report = verify_scene(&scene).unwrap();
    assert!(
        report.is_usable(),
        "независимый подсчёт проверки сошёлся со счётчиками: {:?}",
        report.problems
    );
}

#[test]
fn camera_loss_on_the_first_frame_of_a_size_cut_segment_is_counted_and_shown() {
    let dir = TestDir::new("scene-loss-after-size-cut");
    let scene = dir.path().join("scene");
    let mut writer = SceneWriter::create(&scene, start_with_limits(u64::MAX, frame_len() * 2)).unwrap();
    writer.open_stream(MAIN, camera_source("2")).unwrap();
    write_plain(&mut writer, MAIN, 0..2);
    write_lossy(&mut writer, 2, time_of(4), lost(2));
    let counters = writer.counters();
    finish_stopped(writer, &scene);
    assert_eq!(counters.camera_lost_frames, 2);
    let reader = open_reader(&scene);
    assert_eq!(segments_shape(&reader, MAIN), [("opened", 0, 2), ("size-limit", 2, 1)]);
    assert!(timeline_brief(&reader).contains(&camera_gap(MAIN, 2, 2)));
    assert_eq!(reader.facts().camera_lost_frames, CameraLostFrames::Counted(2));
}

#[test]
fn find_frame_by_index_sequence_exact_time_and_latest_not_after() {
    let dir = TestDir::new("scene-find");
    let mut reader = five_frame_scene(&dir.path().join("scene"));
    let mut find = |query| reader.find_frame(MAIN, query).unwrap().map(|index| index.0);
    let at = |sequence: u64, shift: i64| {
        camera_contract::capture_result::SensorTimestamp::from_nanos(time_of(sequence) + shift)
    };

    assert_eq!(find(FrameQuery::Index(FrameIndex(0))), Some(0));
    assert_eq!(find(FrameQuery::Index(FrameIndex(4))), Some(4));
    assert_eq!(find(FrameQuery::Index(FrameIndex(5))), None);

    assert_eq!(find(FrameQuery::Sequence(FrameSequence(12))), Some(2));
    assert_eq!(find(FrameQuery::Sequence(FrameSequence(14))), Some(4));
    assert_eq!(find(FrameQuery::Sequence(FrameSequence(9))), None);
    assert_eq!(find(FrameQuery::Sequence(FrameSequence(15))), None);

    assert_eq!(find(FrameQuery::At(at(13, 0))), Some(3));
    assert_eq!(find(FrameQuery::At(at(13, 1))), None, "между кадрами точного нет");
    assert_eq!(find(FrameQuery::At(at(10, -1))), None);
    assert_eq!(find(FrameQuery::At(at(14, 1))), None);

    assert_eq!(find(FrameQuery::LatestAtOrBefore(at(13, 0))), Some(3));
    assert_eq!(find(FrameQuery::LatestAtOrBefore(at(13, 5))), Some(3));
    assert_eq!(find(FrameQuery::LatestAtOrBefore(at(10, 0))), Some(0));
    assert_eq!(
        find(FrameQuery::LatestAtOrBefore(at(10, -1))),
        None,
        "раньше первого кадра"
    );
    assert_eq!(find(FrameQuery::LatestAtOrBefore(at(14, 1_000_000_000))), Some(4));
    assert!(matches!(
        reader.find_frame(SECONDARY, FrameQuery::Index(FrameIndex(0))),
        Err(SceneReadError::StreamAbsent { stream: SECONDARY })
    ));
}

#[test]
fn find_frame_on_a_camera_switch_with_overlapping_timestamps_prefers_the_later_camera() {
    let dir = TestDir::new("scene-find-overlap");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    let repeating = Some(RequestOrigin::Repeating);
    for (sequence, time) in [(0, 100), (1, 200), (2, 300)] {
        write_ok(
            &mut writer,
            MAIN,
            header_at(sequence, ms(time), repeating, CameraLossBefore::OnPace),
        );
    }
    writer
        .change_stream(MAIN, camera_source("3"), InterruptionCause::CameraSwitched)
        .unwrap();
    // Новая камера начала снимать чуть раньше последнего кадра старой: метки перекрылись.
    for (sequence, time) in [(5, 290), (6, 390), (7, 490)] {
        write_ok(
            &mut writer,
            MAIN,
            header_at(sequence, ms(time), repeating, CameraLossBefore::OnPace),
        );
    }
    finish_stopped(writer, &scene);

    let mut reader = open_reader(&scene);
    let mut find = |query| reader.find_frame(MAIN, query).unwrap().map(|index| index.0);
    let at = |milliseconds: i64| camera_contract::capture_result::SensorTimestamp::from_nanos(ms(milliseconds));
    assert_eq!(
        find(FrameQuery::At(at(300))),
        Some(2),
        "точный кадр старой камеры найден в перекрытии"
    );
    assert_eq!(find(FrameQuery::At(at(290))), Some(3));
    assert_eq!(find(FrameQuery::LatestAtOrBefore(at(295))), Some(3));
    assert_eq!(
        find(FrameQuery::LatestAtOrBefore(at(289))),
        Some(1),
        "до новой камеры верна старая"
    );
    assert_eq!(find(FrameQuery::LatestAtOrBefore(at(10_000))), Some(5));
    assert_eq!(find(FrameQuery::Sequence(FrameSequence(2))), Some(2));
    assert_eq!(find(FrameQuery::Sequence(FrameSequence(5))), Some(3));
}

#[test]
fn frame_past_the_end_is_out_of_range_and_names_the_written_count() {
    let dir = TestDir::new("scene-out-of-range");
    let mut reader = five_frame_scene(&dir.path().join("scene"));
    for requested in [5, 6, 1_000] {
        let error = reader.frame(MAIN, FrameIndex(requested)).expect_err("кадра нет");
        assert!(
            matches!(&error, SceneReadError::FrameOutOfRange { stream: MAIN, requested: FrameIndex(found), written: 5 } if *found == requested),
            "{error:?}"
        );
    }
    assert!(matches!(
        reader.frame(SECONDARY, FrameIndex(0)),
        Err(SceneReadError::StreamAbsent { stream: SECONDARY })
    ));
    assert!(reader.frame(MAIN, FrameIndex(4)).is_ok(), "последний кадр на месте");
}

#[test]
fn frame_bytes_read_correctly_from_many_threads_and_short_buffer_is_an_error() {
    let dir = TestDir::new("scene-threads");
    let mut reader = five_frame_scene(&dir.path().join("scene"));
    let places: Vec<_> = (0..5)
        .map(|index| (10 + index, reader.frame(MAIN, FrameIndex(index)).unwrap().bytes))
        .collect();
    std::thread::scope(|scope| {
        for thread in 0..8usize {
            let places = &places;
            scope.spawn(move || {
                let mut buffer = vec![0u8; frame_len() as usize];
                for round in 0..40usize {
                    // Каждый поток обходит кадры в своём порядке, чтобы чтения перемешивались.
                    for step in 0..places.len() {
                        let (sequence, bytes) = &places[(step + thread + round) % places.len()];
                        bytes.read_into(&mut buffer).expect("чтение");
                        assert_eq!(buffer, pixels(MAIN, *sequence), "поток {thread}, кадр {sequence}");
                    }
                }
            });
        }
    });

    let (sequence, bytes) = &places[1];
    let length = frame_len() as usize;
    let error = bytes
        .read_into(&mut vec![0u8; length - 1])
        .expect_err("буфер короче кадра");
    assert!(
        matches!(error, SceneReadError::FrameBufferSize { frame_bytes, buffer_bytes } if frame_bytes == frame_len() && buffer_bytes == length - 1),
        "{error:?}"
    );
    // Буфер длиннее кадра принят; хвост за кадром не тронут.
    let mut long = vec![0xAB; length + 10];
    bytes.read_into(&mut long).unwrap();
    assert_eq!(long[..length], pixels(MAIN, *sequence)[..]);
    assert!(long[length..].iter().all(|byte| *byte == 0xAB));
}

#[test]
fn segment_without_frames_after_stream_change_is_readable() {
    let dir = TestDir::new("scene-empty-last-segment");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..2);
    writer
        .change_stream(MAIN, camera_source("3"), InterruptionCause::CameraSwitched)
        .unwrap();
    finish_stopped(writer, &scene);

    let mut reader = open_reader(&scene);
    assert_eq!(segments_shape(&reader, MAIN), [("opened", 0, 2), ("changed", 2, 0)]);
    assert!(reader.segments(MAIN).unwrap()[1].span.is_none());
    assert_eq!(reader.frame_count(MAIN).unwrap(), 2);
    assert!(matches!(
        reader.frame(MAIN, FrameIndex(2)),
        Err(SceneReadError::FrameOutOfRange { written: 2, .. })
    ));
    assert_eq!(
        reader.find_frame(MAIN, FrameQuery::Sequence(FrameSequence(1))).unwrap(),
        Some(FrameIndex(1))
    );
    assert_eq!(read_frame_bytes(&mut reader, MAIN, 1), pixels(MAIN, 1));
    let timeline = timeline_brief(&reader);
    assert_eq!(timeline.len(), 4);
    assert_eq!(timeline[3], began(MAIN, 2, true));
    assert!(verify_scene(&scene).unwrap().is_usable());
}

#[test]
fn empty_segments_from_repeated_pauses_do_not_hide_the_frames_after_them() {
    let dir = TestDir::new("scene-empty-middle-segments");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..2);
    pause_resume(&mut writer, ms(1_000), ms(1_050));
    pause_resume(&mut writer, ms(1_100), ms(1_150));
    write_plain(&mut writer, MAIN, 6..8);
    pause_resume(&mut writer, ms(5_000), ms(5_100));
    finish_stopped(writer, &scene);

    let mut reader = open_reader(&scene);
    assert_eq!(
        segments_shape(&reader, MAIN),
        [
            ("opened", 0, 2),
            ("resumed", 2, 0),
            ("resumed", 2, 2),
            ("resumed", 4, 0)
        ]
    );
    assert_eq!(reader.frame_count(MAIN).unwrap(), 4);
    for (index, sequence) in [(2, 6), (3, 7)] {
        assert_eq!(read_frame_bytes(&mut reader, MAIN, index), pixels(MAIN, sequence));
    }
    let timeline = without_pause_times(timeline_brief(&reader));
    let paused_before_frame_2 = timeline.iter().filter(|item| **item == paused_gap(MAIN, 2)).count();
    assert_eq!(paused_before_frame_2, 2, "обе паузы до кадра 2 видны на ленте");
    assert_eq!(
        timeline
            .iter()
            .filter(|item| matches!(item, Brief::Frame { .. }))
            .count(),
        4
    );
    assert!(reader.frame(MAIN, FrameIndex(4)).is_err());
}
