//! Потери и сбои: любая потеря рекордера кончает сцену на последнем целом кадре (FR69), потеря камерой — пометка,
//! сбой накопителя и предел объёма — конец с причиной; записанное цело, лизинги не текут.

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
use raw_series::scene::{CameraLossBefore, SceneEnding, SceneStream};
use raw_series::{FrameIndex, SkipReason};
use raw_series_recorder::{FileFramesStorage, FramesStoragePort, PrepareRefusal, SceneRecorderConfig, StopReason};

fn rig_with(label: &str, tweak: impl FnOnce(&mut SceneRecorderConfig)) -> SceneRig {
    let mut config = test_config();
    tweak(&mut config);
    SceneRig::with_options(
        label,
        RigOptions {
            config,
            ..RigOptions::default()
        },
    )
}

/// Сколько байт занимает на накопителе один кадр сцены: зависит от накопителя (с добивкой до блока или без).
fn record_bytes_of_one_frame(storage: Arc<dyn FramesStoragePort>) -> u64 {
    let rig = SceneRig::with_options(
        "record-size",
        RigOptions {
            storage,
            ..RigOptions::default()
        },
    );
    let run = rig.prepare_ok("scene-size");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(2);
    wait_for("кадр записан", || {
        run.scene.snapshot().main.frames_written == 1
    });
    let bytes = run.scene.snapshot().main.bytes_written;
    let _ = rig.stop_and_finish(run, StopReason::ByUser);
    bytes
}

#[test]
fn queue_overflow_ends_the_scene_on_the_last_whole_frame_and_names_the_lost_one() {
    let rig = SceneRig::new("queue-overflow");
    let run = rig.prepare_ok("scene-overflow");
    let boundary = rig.start_recording(&run, 1);
    rig.main.read_gate.close();

    // Кадр границы застревает в порту чтения; очередь (4) заполняется; остальные — брак.
    rig.main.offer_next_frame(); // перед границей
    rig.main.offer_next_frame(); // кадр границы
    wait_for("чтение кадра встало у ворот", || {
        rig.main.read_gate.blocked_reads() == 1
    });
    for _ in 0..4 {
        rig.main.offer_next_frame();
    }
    let first_lost = rig.next_main_sequence();
    for _ in 0..3 {
        rig.main.offer_next_frame();
    }
    assert_eq!(
        rig.main.stream.counters().lossless_defects,
        3,
        "потери названы очередью"
    );
    rig.main.read_gate.open_for_good();

    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    let SceneEnding::RecorderLost {
        stream,
        sequence,
        sensor_timestamp,
        reason,
    } = ending.clone()
    else {
        panic!("ждали потерю рекордера: {ending:?}");
    };
    assert_eq!(stream, SceneStream::Main);
    assert_eq!(
        sequence.map(|sequence| sequence.0),
        Some(first_lost),
        "назван ПЕРВЫЙ потерянный кадр"
    );
    assert_eq!(sensor_timestamp, Some(rig.main.timestamp_of(first_lost)));
    assert_eq!(reason, SkipReason::QueueOverflow);
    assert_eq!(
        finished.ending, ending,
        "stop() после самоокончания возвращает причину рекордера"
    );
    finished.assert_verifies();
    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(
        sequences,
        (boundary.0..first_lost).collect::<Vec<_>>(),
        "последний кадр сцены — прямо перед потерянным, дыр нет"
    );
    for (index, sequence) in sequences.iter().enumerate() {
        assert_eq!(
            recorded_bytes(&mut reader, SceneStream::Main, index as u64),
            rig.main.bytes_of(*sequence)
        );
    }
    let lost_events = events_named(&finished.journal_lines, "scene_frame_not_recorded");
    assert_eq!(lost_events.len(), 1, "потеря названа в журнале один раз");
    assert_eq!(lost_events[0]["seq"], first_lost);
    assert_eq!(
        lost_events[0]["stream"], "main",
        "событие называет поток потерянного кадра"
    );
    assert_eq!(lost_events[0]["reason"], "queue_overflow");
    let ended = events_named(&finished.journal_lines, "scene_ended");
    assert_eq!(ended[0]["reason"], "recorder_lost");
    assert_eq!(ended[0]["last_seq"], first_lost - 1);
}

#[test]
fn an_unreadable_buffer_ends_the_scene_with_the_frame_named_and_earlier_frames_kept() {
    let rig = SceneRig::new("unreadable");
    let run = rig.prepare_ok("scene-unreadable");
    let boundary = rig.start_recording(&run, 1);
    let broken = boundary.0 + 3;
    rig.main.failing_sequences.lock().unwrap().insert(broken);

    rig.main.offer_settled(1 + 6);
    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert!(
        matches!(
            ending,
            SceneEnding::RecorderLost { sequence: Some(sequence), reason: SkipReason::BufferReadFailed, .. } if sequence.0 == broken
        ),
        "{ending:?}"
    );
    finished.assert_verifies();
    let mut reader = finished.reader();
    assert_eq!(
        recorded_sequences(&mut reader, SceneStream::Main),
        (boundary.0..broken).collect::<Vec<_>>()
    );
    let lost_events = events_named(&finished.journal_lines, "scene_frame_not_recorded");
    assert_eq!(lost_events[0]["seq"], broken);
    assert_eq!(lost_events[0]["reason"], "buffer_read_failed");
}

#[test]
fn a_port_error_after_the_bytes_were_copied_does_not_lose_the_frame() {
    let rig = SceneRig::new("late-port-error");
    let run = rig.prepare_ok("scene-late-error");
    let boundary = rig.start_recording(&run, 1);
    rig.main
        .error_after_visit_sequences
        .lock()
        .unwrap()
        .insert(boundary.0 + 1);

    rig.main.offer_settled(1 + 3);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped);
    let mut reader = finished.reader();
    assert_eq!(
        recorded_sequences(&mut reader, SceneStream::Main).len(),
        3,
        "кадр записан несмотря на поздний сбой порта"
    );
}

#[test]
fn a_panic_in_the_read_port_ends_the_scene_as_a_write_failure_and_returns_the_frame() {
    let rig = SceneRig::new("port-panic");
    let run = rig.prepare_ok("scene-panic");
    let boundary = rig.start_recording(&run, 1);
    rig.main
        .panic_on_sequence
        .store(boundary.0 + 2, std::sync::atomic::Ordering::SeqCst);

    rig.main.offer_next_frame();
    rig.main.offer_next_frame();
    rig.main.offer_next_frame();
    rig.main.offer_next_frame();
    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert!(matches!(ending, SceneEnding::WriteFailed { .. }), "{ending:?}");
    finished.assert_verifies();
}

#[test]
fn camera_loss_is_marked_on_the_frame_after_the_gap_and_the_scene_goes_on() {
    let rig = SceneRig::new("camera-loss");
    let run = rig.prepare_ok("scene-camera-loss");
    let boundary = rig.start_recording(&run, 1);

    rig.main.offer_settled(1 + 10);
    rig.main.skip_camera_frames(2);
    rig.main.offer_settled(5);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(finished.ending, SceneEnding::Stopped, "потеря камерой сцену не кончает");
    let mut reader = finished.reader();
    let count = reader.frame_count(SceneStream::Main).unwrap();
    assert_eq!(count, 15);
    let marks: Vec<(u64, CameraLossBefore)> = (0..count)
        .map(|index| {
            let frame = reader.frame(SceneStream::Main, FrameIndex(index)).unwrap();
            (frame.passport.sequence.0, frame.camera_loss_before)
        })
        .filter(|(_, mark)| matches!(mark, CameraLossBefore::Lost { .. }))
        .collect();
    assert_eq!(marks.len(), 1, "ровно одна пометка: {marks:?}");
    // Номер кадра в потоке считает хаб по доставленным кадрам: дыра камеры номера не занимает.
    assert_eq!(marks[0].0, boundary.0 + 10, "пометка стоит на первом кадре после дыры");
    assert_eq!(marks[0].1.lost_frames(), 2);
}

#[test]
fn a_full_disk_ends_the_scene_with_out_of_space_and_keeps_what_was_written() {
    let frame_bytes = record_bytes_of_one_frame(Arc::new(LimitedStorage { limit_bytes: u64::MAX }));
    let rig = SceneRig::with_options(
        "disk-full",
        RigOptions {
            storage: Arc::new(LimitedStorage {
                limit_bytes: frame_bytes * 5,
            }),
            ..RigOptions::default()
        },
    );
    let run = rig.prepare_ok("scene-disk-full");
    let boundary = rig.start_recording(&run, 1);

    for _ in 0..12 {
        rig.main.offer_next_frame();
        std::thread::sleep(Duration::from_millis(3));
    }
    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(ending, SceneEnding::OutOfSpace);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(
        sequences,
        (boundary.0..boundary.0 + 5).collect::<Vec<_>>(),
        "записаны кадры, что поместились, без дыр"
    );
}

#[test]
fn the_size_limit_ends_the_scene_exactly_on_the_last_frame_that_fits() {
    let frame_bytes = record_bytes_of_one_frame(Arc::new(FileFramesStorage));
    let rig = rig_with("size-limit", |config| {
        config.scene_limit_bytes = frame_bytes * 10;
        config.segment_limit_bytes = frame_bytes * 10;
    });
    let run = rig.prepare_ok("scene-size-limit");
    let boundary = rig.start_recording(&run, 1);

    for _ in 0..16 {
        rig.main.offer_next_frame();
        std::thread::sleep(Duration::from_millis(3));
    }
    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(ending, SceneEnding::SizeLimit);
    finished.assert_verifies();
    let mut reader = finished.reader();
    let sequences = recorded_sequences(&mut reader, SceneStream::Main);
    assert_eq!(sequences.len(), 10, "поместилось ровно десять кадров");
    assert_eq!(
        sequences.last(),
        Some(&(boundary.0 + 9)),
        "кадр, который не поместился, не записан"
    );
    let ended = events_named(&finished.journal_lines, "scene_ended");
    assert_eq!(ended[0]["reason"], "size_limit");
    assert_eq!(ended[0]["last_seq"], boundary.0 + 9);
}

#[test]
fn too_little_free_space_refuses_the_start_and_leaves_no_scene_files() {
    let rig = SceneRig::new("little-space");
    rig.free_space.store(5_000, std::sync::atomic::Ordering::SeqCst);

    let refusal = rig
        .prepare("scene-no-space", SceneSetup::default())
        .err()
        .expect("отказ");

    let PrepareRefusal::NotEnoughSpace {
        free_bytes,
        available_bytes,
        needed_bytes,
    } = refusal
    else {
        panic!("ждали отказ «мало места»: {refusal:?}");
    };
    assert_eq!(free_bytes, 5_000);
    assert!(available_bytes < needed_bytes);
    let entries: Vec<_> = std::fs::read_dir(rig.root.path().join("scene-no-space"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.iter().all(|name| name.ends_with(".journal.jsonl")),
        "до проверки места ни манифеста, ни файлов кадров нет: {entries:?}"
    );
    rig.assert_no_leaked_leases();
}

#[test]
fn a_camera_that_goes_silent_during_the_scene_interrupts_it() {
    let rig = rig_with("stall", |config| config.frame_stall_timeout_ms = 150);
    let run = rig.prepare_ok("scene-stall");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);

    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert!(
        matches!(&ending, SceneEnding::CameraInterrupted { cause: raw_series::InterruptionCause::Other { message } } if message.contains("кадры не приходили")),
        "{ending:?}"
    );
    finished.assert_verifies();
    assert_eq!(
        events_named(&finished.journal_lines, "scene_ended")[0]["reason"],
        "camera_interrupted"
    );
}

#[test]
fn an_ended_stream_is_a_camera_disconnect_not_a_restart() {
    let rig = SceneRig::new("stream-ended");
    let run = rig.prepare_ok("scene-ended");
    rig.start_recording(&run, 1);
    rig.main.offer_settled(1 + 3);

    rig.main.end_stream();
    let ending = rig.wait_for_self_ending(&run);
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert_eq!(
        ending,
        SceneEnding::CameraInterrupted {
            cause: raw_series::InterruptionCause::CameraDisconnected
        }
    );
    finished.assert_verifies();
}

#[test]
fn a_stalled_disk_does_not_hang_the_scene_it_ends_with_a_write_failure() {
    let gate = WriteGate::closed();
    let _open_on_exit = OpenGateOnDrop(Arc::clone(&gate));
    let (storage, _probe) = ScriptedStorage::new(SinkBehavior {
        gate: Some(Arc::clone(&gate)),
        ..SinkBehavior::default()
    });
    let mut config = test_config();
    config.staging_wait_timeout_ms = 200;
    let rig = SceneRig::with_options(
        "disk-stalled",
        RigOptions {
            config,
            storage,
            ..RigOptions::default()
        },
    );
    let run = rig.prepare_ok("scene-stalled");
    rig.start_recording(&run, 1);

    for _ in 0..8 {
        rig.main.offer_next_frame();
        std::thread::sleep(Duration::from_millis(5));
    }
    let ending = rig.wait_for_self_ending(&run);
    gate.open();
    let finished = rig.stop_and_finish(run, StopReason::ByUser);
    rig.assert_no_leaked_leases();

    assert!(
        matches!(&ending, SceneEnding::WriteFailed { message } if message.contains("накопитель встал")),
        "{ending:?}"
    );
    finished.assert_verifies();
}
