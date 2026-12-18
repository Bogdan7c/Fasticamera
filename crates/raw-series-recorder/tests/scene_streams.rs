//! Потоки камер в сцене: смена потока (новый сегмент), вторая камера, пауза и продолжение.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use raw_series::scene::{SceneEnding, SceneStream, SegmentOpening};
use raw_series::{FrameIndex, InterruptionCause};
use raw_series_recorder::{PauseError, StopReason};
use shell_contract::clock::BoottimeNanos;

#[test]
fn a_restarted_stream_opens_a_new_segment_with_the_new_passport_and_the_scene_goes_on() {
    let rig = SceneRig::new("restart");
    let run = rig.prepare_ok("scene-restart");
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 4);

    rig.main.restart_stream(MAIN_CAMERA);
    rig.main.offer_settled(4);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(
        finished.ending,
        SceneEnding::Stopped,
        "перезапуск потока не конец сцены"
    );
    finished.assert_verifies();
    let mut reader = finished.reader();
    let segments = reader.segments(SceneStream::Main).unwrap();
    assert_eq!(segments.len(), 2, "новый поток — новый сегмент");
    assert_eq!(segments[0].opening, SegmentOpening::StreamOpened);
    assert_eq!(
        segments[1].opening,
        SegmentOpening::StreamChanged {
            cause: InterruptionCause::StreamRestarted,
            frames_not_recorded_before: None,
        },
        "очередь была пуста: выбрасывать нечего, пропуска нет"
    );
    assert!(
        events_named(&finished.journal_lines, "scene_frames_discarded").is_empty(),
        "и в журнале пропуска нет"
    );
    assert_eq!(segments[0].frames, 4);
    assert_eq!(segments[1].frames, 4);
    let before = reader.frame(SceneStream::Main, FrameIndex(3)).unwrap();
    let after = reader.frame(SceneStream::Main, FrameIndex(4)).unwrap();
    assert!(
        !Arc::ptr_eq(&before.passport.stream, &after.passport.stream),
        "паспорт нового потока — другой"
    );
    assert_eq!(
        after.passport.sequence.0,
        before.passport.sequence.0 + 1,
        "номера кадров идут дальше"
    );
    assert!(boundary.0 <= before.passport.sequence.0);
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(sequences.len(), 8);
}

#[test]
fn a_lens_switch_stores_the_new_camera_description_once() {
    let rig = SceneRig::new("lens-switch");
    let run = rig.prepare_ok("scene-lens");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);

    rig.main.restart_stream(SECONDARY_CAMERA);
    rig.main.offer_settled(3);
    rig.main.restart_stream(MAIN_CAMERA);
    rig.main.offer_settled(3);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    finished.assert_verifies();
    let reader = finished.reader();
    assert_eq!(reader.camera_description("2").unwrap(), Some(description_bytes_of("2")));
    assert_eq!(reader.camera_description("3").unwrap(), Some(description_bytes_of("3")));
    let requests = rig.descriptions.requests.lock().unwrap().clone();
    assert_eq!(
        requests,
        ["2", "3"],
        "описание каждой камеры взято один раз, вернувшаяся камера не запрашивалась"
    );
}

#[test]
fn a_restart_before_the_first_recorded_frame_still_gives_a_valid_scene() {
    let rig = SceneRig::new("restart-early");
    let run = rig.prepare_ok("scene-early");
    // Поток перезапускается между подготовкой и границей: писатель открыт со старым паспортом.
    rig.main.restart_stream(MAIN_CAMERA);
    rig.main.offer_settled(2);
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 4);

    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    assert_eq!(
        recorded_sequences(&mut reader, SceneStream::Main),
        (boundary.0..boundary.0 + 4).collect::<Vec<_>>()
    );
}

#[test]
fn frames_dropped_from_the_queue_by_a_restart_are_counted_and_the_scene_goes_on() {
    let rig = SceneRig::new("restart-discard");
    let run = rig.prepare_ok("scene-discard");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 2);
    rig.main.read_gate.close();
    rig.main.offer_next_frame();
    wait_for("чтение встало у ворот", || {
        rig.main.read_gate.blocked_reads() == 1
    });
    for _ in 0..3 {
        rig.main.offer_next_frame();
    }

    rig.main.restart_stream(MAIN_CAMERA);
    rig.main.read_gate.open_for_good();
    rig.main.offer_settled(3);
    wait_for("счётчик отброшенных виден", || {
        run.scene.snapshot().counters.frames_discarded_on_stream_change == 3
    });
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let segments: Vec<_> = reader
        .segments(SceneStream::Main)
        .unwrap()
        .into_iter()
        .cloned()
        .collect();
    assert_eq!(segments.len(), 2);

    // Три кадра из очереди выброшены, но пропуск явный: сегмент, открытый перезапуском, называет их номера.
    let last_before = reader
        .frame(SceneStream::Main, FrameIndex(segments[0].frames - 1))
        .unwrap()
        .passport
        .sequence
        .0;
    let first_after = reader
        .frame(SceneStream::Main, FrameIndex(segments[1].first_frame.0))
        .unwrap()
        .passport
        .sequence
        .0;
    let SegmentOpening::StreamChanged {
        cause,
        frames_not_recorded_before: Some(dropped),
    } = &segments[1].opening
    else {
        panic!(
            "сегмент перезапуска обязан назвать выброшенные кадры: {:?}",
            segments[1].opening
        );
    };
    assert_eq!(*cause, InterruptionCause::StreamRestarted);
    assert_eq!(dropped.count.get(), 3);
    assert_eq!(
        dropped.first_sequence.0,
        last_before + 1,
        "выброшенные идут сразу за последним записанным"
    );
    assert_eq!(dropped.last_sequence.0, last_before + 3);
    assert_eq!(
        first_after,
        last_before + 4,
        "новый поток продолжает счёт после выброшенных: дыры без имени нет"
    );

    // Журнал называет тех же кадров одним событием с тем же словом причины.
    let discarded = events_named(&finished.journal_lines, "scene_frames_discarded");
    assert_eq!(discarded.len(), 1, "{discarded:?}");
    let event = discarded[0];
    assert_eq!(event["stream"], "main");
    assert_eq!(event["first_seq"], dropped.first_sequence.0);
    assert_eq!(event["last_seq"], dropped.last_sequence.0);
    assert_eq!(event["count"], 3);
    assert_eq!(event["reason"], "stream_changed");
    assert!(
        events_named(&finished.journal_lines, "scene_frame_not_recorded").is_empty(),
        "это не потеря рекордера и не конец сцены"
    );
}

#[test]
fn frames_dropped_by_a_restart_with_the_same_passport_still_get_a_segment_that_names_them() {
    let rig = SceneRig::new("restart-same-passport");
    let run = rig.prepare_ok("scene-same-passport");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 2);
    rig.main.read_gate.close();
    rig.main.offer_next_frame();
    wait_for("чтение встало у ворот", || {
        rig.main.read_gate.blocked_reads() == 1
    });
    for _ in 0..2 {
        rig.main.offer_next_frame();
    }

    rig.main.restart_stream_keeping_passport();
    rig.main.read_gate.open_for_good();
    rig.main.offer_settled(3);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(
        finished.ending,
        SceneEnding::Stopped,
        "прежний паспорт после прерывания — не конец сцены"
    );
    finished.assert_verifies();
    let mut reader = finished.reader();
    let segments: Vec<_> = reader
        .segments(SceneStream::Main)
        .unwrap()
        .into_iter()
        .cloned()
        .collect();
    assert_eq!(segments.len(), 2, "пропуск назван в заголовке нового сегмента");
    let SegmentOpening::StreamChanged {
        frames_not_recorded_before: Some(dropped),
        ..
    } = &segments[1].opening
    else {
        panic!("сегмент обязан назвать выброшенные кадры: {:?}", segments[1].opening);
    };
    assert_eq!(dropped.count.get(), 2);
    let last_before = reader
        .frame(SceneStream::Main, FrameIndex(segments[0].frames - 1))
        .unwrap()
        .passport
        .sequence
        .0;
    assert_eq!(
        (dropped.first_sequence.0, dropped.last_sequence.0),
        (last_before + 1, last_before + 2)
    );
}

#[test]
fn pause_drops_frames_resume_opens_a_new_segment_and_a_quiet_pause_is_not_an_interruption() {
    let mut config = test_config();
    config.frame_stall_timeout_ms = 150;
    let rig = SceneRig::with_options(
        "pause",
        RigOptions {
            config,
            ..RigOptions::default()
        },
    );
    let run = rig.prepare_ok("scene-pause");
    assert_eq!(
        run.scene.pause(BoottimeNanos::from_nanos(1)),
        Err(PauseError::NotStarted),
        "до границы паузы нет"
    );
    let boundary = rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 4);
    wait_for("кадры записаны", || {
        run.scene.snapshot().main.frames_written == 4
    });

    let paused_at = BoottimeNanos::from_nanos(rig.main.timestamp_of(boundary.0 + 4).as_nanos());
    run.scene.pause(paused_at).expect("пауза");
    assert_eq!(run.scene.pause(paused_at), Err(PauseError::AlreadyPaused));
    rig.main.offer_settled(3); // эти кадры в сцену не идут
    std::thread::sleep(Duration::from_millis(400)); // молчание дольше срока, но на паузе
    assert_eq!(run.scene.snapshot().ending, None, "тишина на паузе — не обрыв камеры");

    let resumed_at = BoottimeNanos::from_nanos(rig.main.timestamp_of(boundary.0 + 8).as_nanos());
    run.scene.resume(resumed_at).expect("продолжение");
    assert_eq!(run.scene.resume(resumed_at), Err(PauseError::NotPaused));
    rig.main.offer_settled(4);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let segments = reader.segments(SceneStream::Main).unwrap();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].frames, 4);
    assert_eq!(segments[1].opening, SegmentOpening::Resumed { paused_at, resumed_at });
    assert_eq!(segments[1].frames, 4);
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(
        sequences,
        (boundary.0..boundary.0 + 4)
            .chain(boundary.0 + 7..boundary.0 + 11)
            .collect::<Vec<_>>(),
        "кадры паузы в сцене не записаны"
    );
}

#[test]
fn the_secondary_camera_records_into_its_own_segments_from_the_main_start() {
    let rig = SceneRig::with_options(
        "dual",
        RigOptions {
            with_secondary_camera: true,
            ..RigOptions::default()
        },
    );
    let secondary = rig.secondary.as_ref().expect("вторая камера");
    let run = rig.prepare_ok("scene-dual");
    // Граница — на основной камере; обе камеры идут вперёд вместе, вторая видит больше кадров до границы,
    // чем придерживается за раз: лишнее отбрасывается, старт не отказан.
    let boundary = rig.start_recording(&run, 8);
    for _ in 0..8 + 6 {
        rig.main.offer_next_frame();
        secondary.offer_next_frame();
        rig.main.settle();
        secondary.settle();
    }
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let main_sequences = recorded_sequences(&mut reader, SceneStream::Main);
    let secondary_sequences = recorded_sequences(&mut reader, SceneStream::Secondary);
    assert_eq!(main_sequences, (boundary.0..boundary.0 + 6).collect::<Vec<_>>());
    assert_eq!(
        secondary_sequences, main_sequences,
        "вторая камера пишется с кадра, чья метка не раньше метки первого кадра основной"
    );
    for (index, sequence) in secondary_sequences.iter().enumerate() {
        assert_eq!(
            recorded_bytes(&mut reader, SceneStream::Secondary, index as u64),
            secondary.bytes_of(*sequence)
        );
        assert_eq!(
            recorded_bytes(&mut reader, SceneStream::Main, index as u64),
            rig.main.bytes_of(*sequence)
        );
    }
    assert_eq!(reader.camera_description("3").unwrap(), Some(description_bytes_of("3")));
}
