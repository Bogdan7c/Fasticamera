//! Правила писателя сцены: предел объёма, закрытие потерей и сбоем, отказ принять неверный вызов без отравления,
//! выравнивание записи, сброс на носитель, связь с журналом и манифест по ходу записи.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod scene_support;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use common::*;
use raw_series::DurableWrite;
use raw_series::crc32c::crc32c;
use raw_series::scene::SensorKind;
use raw_series::scene::{
    AudioBlockHeader, AudioTimeSource, ConfigPart, DataSync, JournalAtClosing, JournalLink, SceneClosing,
    SceneCompletion, SceneEnding, SceneFrameOutcome, SceneProblem, SceneReader, SceneVerifyWarning, SceneWriteError,
    SceneWriter, verify_scene,
};
use raw_series::{FrameIndex, InterruptionCause, SeriesReader, SeriesWriter, SkipReason};
use scene_support::sensors::TestSensor;
use scene_support::sinks::{IO_OS_ERROR, NO_SPACE_OS_ERROR, SinkPlan};
use scene_support::*;
use shell_contract::clock::BoottimeNanos;

fn write_outcome<Sink: DurableWrite>(writer: &mut SceneWriter<Sink>, sequence: u64) -> SceneFrameOutcome {
    writer
        .write_frame(MAIN, plain_header(sequence), &pixels(MAIN, sequence))
        .expect("вызов принят")
}

#[test]
fn scene_limit_is_exact_a_frame_that_fits_is_written_and_the_next_is_refused() {
    let len = frame_len();
    // (предел объёма, сколько кадров должно поместиться): ровно впритык, на байт меньше и больше, ноль.
    for (limit, fits) in [(3 * len, 3), (3 * len - 1, 2), (3 * len + 1, 3), (0, 0)] {
        let dir = TestDir::new("scene-limit");
        let scene = dir.path().join("scene");
        let mut writer = SceneWriter::create(&scene, start_with_limits(limit, u64::MAX)).unwrap();
        writer.open_stream(MAIN, camera_source("2")).unwrap();
        for sequence in 0..fits {
            assert_eq!(write_outcome(&mut writer, sequence), written(sequence));
        }
        let (files_before, counters_before) = (snapshot(&scene), writer.counters());
        // Отказ повторяется и не меняет ни файлов, ни счётчиков (даже потерю камерой перед кадром не засчитывает).
        let refused = header_at(fits, time_of(fits), None, lost(5));
        for _ in 0..2 {
            let outcome = writer
                .write_frame(MAIN, refused, &pixels(MAIN, fits))
                .expect("не ошибка, а ответ");
            assert_eq!(outcome, SceneFrameOutcome::SceneFull, "предел {limit}");
        }
        assert_eq!(snapshot(&scene), files_before);
        assert_eq!(writer.counters(), counters_before);

        let summary = finish_with(writer, &scene, SceneEnding::SizeLimit);
        assert_eq!(summary.ending, SceneEnding::SizeLimit);
        assert_eq!(summary.counters.written, fits);
        assert_eq!(summary.counters.frames_file_bytes, fits * len);
        assert_eq!(summary.counters.camera_lost_frames, 0);
        let reader = open_reader(&scene);
        assert_eq!(reader.frame_count(MAIN).unwrap(), fits);
        assert_eq!(reader.completion(), &ended(SceneEnding::SizeLimit));
        if fits > 0 {
            assert!(verify_scene(&scene).unwrap().is_usable(), "предел {limit}");
        }
    }
}

#[test]
fn scene_limit_is_shared_by_streams_and_counts_every_cut_file() {
    let dir = TestDir::new("scene-limit-streams");
    let scene = dir.path().join("scene");
    let mut writer = SceneWriter::create(&scene, start_with_limits(4 * frame_len(), 2 * frame_len())).unwrap();
    writer.open_stream(MAIN, camera_source("2")).unwrap();
    writer.open_stream(SECONDARY, camera_source("1")).unwrap();
    write_plain(&mut writer, MAIN, 0..2);
    write_plain(&mut writer, SECONDARY, 0..1);
    write_plain(&mut writer, MAIN, 2..3); // этот кадр открывает второй файл основной камеры
    let refused =
        |writer: &mut SceneWriter, stream| writer.write_frame(stream, plain_header(9), &pixels(stream, 9)).unwrap();
    assert_eq!(refused(&mut writer, SECONDARY), SceneFrameOutcome::SceneFull);
    assert_eq!(refused(&mut writer, MAIN), SceneFrameOutcome::SceneFull);
    assert_eq!(writer.counters().written, 4);
    let summary = finish_with(writer, &scene, SceneEnding::SizeLimit);
    assert_eq!(summary.counters.frames_file_bytes, 4 * frame_len());
    assert_eq!(
        segments_shape(&open_reader(&scene), MAIN),
        [("opened", 0, 2), ("size-limit", 2, 1)]
    );
}

#[test]
fn recorder_loss_closes_the_scene_at_the_last_whole_frame_and_names_the_lost_one() {
    let dir = TestDir::new("scene-recorder-lost");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..4);
    let ending = SceneEnding::RecorderLost {
        stream: MAIN,
        sequence: Some(FrameSequence(4)),
        sensor_timestamp: Some(SensorTimestamp::from_nanos(time_of(4))),
        reason: SkipReason::QueueOverflow,
    };
    let summary = finish_with(writer, &scene, ending.clone());
    assert_eq!(summary.ending, ending);

    let mut reader = open_reader(&scene);
    assert_eq!(reader.completion(), &SceneCompletion::Ended { ending });
    assert_eq!(reader.frame_count(MAIN).unwrap(), 4);
    for sequence in 0..4 {
        assert_eq!(read_frame_bytes(&mut reader, MAIN, sequence), pixels(MAIN, sequence));
    }
    // Внутри сцены потери нет: после последнего целого кадра на ленте ничего не стоит.
    let expected: Vec<Brief> = [began(MAIN, 0, false)]
        .into_iter()
        .chain((0..4).map(|n| framed(MAIN, n, n)))
        .collect();
    assert_eq!(timeline_brief(&reader), expected);
    assert!(verify_scene(&scene).unwrap().is_usable());
}

#[test]
fn storage_error_mid_write_poisons_the_writer_and_finish_keeps_what_was_written() {
    let dir = TestDir::new("scene-poisoned");
    let scene = dir.path().join("scene");
    let torn = |_: &str| SinkPlan::failing(2, IO_OS_ERROR).torn();
    let mut writer = sink_writer(&scene, (u64::MAX, u64::MAX), torn);
    // Датчик открыт до отказа: после него новый уже не откроется, а писать в открытый нельзя.
    let mut gyro = TestSensor::open(&mut writer, SensorKind::Gyroscope);
    write_plain(&mut writer, MAIN, 0..2);
    let counters = writer.counters();
    let error = writer
        .write_frame(MAIN, plain_header(2), &pixels(MAIN, 2))
        .expect_err("приёмник отказал");
    assert!(
        matches!(error, SceneWriteError::Io { .. }) && !error.is_out_of_space(),
        "{error:?}"
    );
    assert_eq!(writer.counters(), counters, "кадр с отказом не засчитан");

    // Всё дальнейшее — Poisoned, и ни один вызов не пишет в файлы.
    let files = snapshot(&scene);
    let still_poisoned = |result: Result<(), SceneWriteError>| {
        assert!(matches!(result, Err(SceneWriteError::Poisoned)), "{result:?}");
    };
    let sample = scene_support::sensors::gyro_as_sample(&common::gyro_sample(1));
    still_poisoned(writer.write_frame(MAIN, plain_header(3), &pixels(MAIN, 3)).map(drop));
    still_poisoned(gyro.try_append(&mut writer, &[sample]));
    still_poisoned(gyro.try_lose(&mut writer, BoottimeNanos::from_nanos(5), None));
    still_poisoned(
        writer
            .open_sensor(raw_series::scene::synthetic::sensor_descriptor(
                SensorKind::Gravity,
                None,
            ))
            .map(drop),
    );
    still_poisoned(writer.store_camera_description("2", b"FCMD"));
    still_poisoned(writer.store_config(ConfigPart::Look, "{}"));
    still_poisoned(writer.pause(BoottimeNanos::from_nanos(1)));
    still_poisoned(writer.change_stream(MAIN, camera_source("3"), InterruptionCause::CameraSwitched));
    assert_eq!(snapshot(&scene), files);

    let ending = SceneEnding::WriteFailed {
        message: error.to_string(),
    };
    let summary = finish_with(writer, &scene, ending.clone());
    assert_eq!((summary.ending, summary.counters.written), (ending, 2));
    let mut reader = open_reader(&scene);
    assert_eq!(reader.frame_count(MAIN).unwrap(), 2);
    for sequence in 0..2 {
        assert_eq!(read_frame_bytes(&mut reader, MAIN, sequence), pixels(MAIN, sequence));
    }
    let report = verify_scene(&scene).unwrap();
    assert!(
        report.is_usable(),
        "обрывок кадра за последним целым не должен портить сцену: {:?}",
        report.problems
    );
}

#[test]
fn no_space_is_recognised_as_out_of_space_and_other_errors_are_not() {
    let dir = TestDir::new("scene-enospc");
    let scene = dir.path().join("scene");
    let mut writer = sink_writer(&scene, (u64::MAX, u64::MAX), |_| {
        SinkPlan::failing(1, NO_SPACE_OS_ERROR)
    });
    write_plain(&mut writer, MAIN, 0..1);
    let error = writer
        .write_frame(MAIN, plain_header(1), &pixels(MAIN, 1))
        .expect_err("нет места");
    assert!(
        error.is_out_of_space() && matches!(error, SceneWriteError::OutOfSpace { .. }),
        "{error:?}"
    );
    assert_eq!(
        finish_with(writer, &scene, SceneEnding::OutOfSpace).ending,
        SceneEnding::OutOfSpace
    );
    assert_eq!(open_reader(&scene).frame_count(MAIN).unwrap(), 1);
}

#[test]
fn refused_frame_and_pause_calls_neither_poison_the_writer_nor_leave_traces() {
    let dir = TestDir::new("scene-refused-frames");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 5..8);
    let short = vec![0u8; frame_len() as usize - 1];
    let with = |sequence, time_nanos| {
        header_at(
            sequence,
            time_nanos,
            Some(camera_contract::three_a::RequestOrigin::Repeating),
            raw_series::scene::CameraLossBefore::OnPace,
        )
    };
    let write = |writer: &mut SceneWriter, header| writer.write_frame(MAIN, header, &pixels(MAIN, 8)).map(drop);

    assert_refused(
        &scene,
        "BufferLengthMismatch { expected_bytes: 192, actual_bytes: 191 }",
        || writer.write_frame(MAIN, plain_header(8), &short),
    );
    assert_refused(&scene, "FrameOutOfOrder", || write(&mut writer, plain_header(7))); // тот же номер
    assert_refused(&scene, "FrameOutOfOrder", || write(&mut writer, plain_header(3))); // номер назад
    assert_refused(&scene, "FrameOutOfOrder", || write(&mut writer, with(8, time_of(7)))); // метка равна прежней
    assert_refused(&scene, "FrameOutOfOrder", || {
        write(&mut writer, with(8, time_of(7) - 1))
    }); // метка назад
    assert_refused(&scene, "StreamNotOpened { stream: Secondary }", || {
        writer.write_frame(SECONDARY, plain_header(0), &pixels(SECONDARY, 0))
    });
    assert_refused(&scene, "StreamNotOpened", || writer.frame_stager(SECONDARY));
    assert_refused(&scene, "StreamNotOpened", || {
        writer.change_stream(SECONDARY, camera_source("1"), InterruptionCause::CameraSwitched)
    });
    assert_refused(&scene, "StreamAlreadyOpened", || {
        writer.open_stream(MAIN, camera_source("2"))
    });
    let empty_cell = writer.frame_stager(MAIN).unwrap().new_cell();
    assert_refused(&scene, "StagedFrameRejected", || {
        writer.write_staged_frame(MAIN, plain_header(8), &empty_cell)
    });

    // Писатель здоров: следующий верный кадр проходит.
    assert_eq!(write_outcome(&mut writer, 8), written(3));
    assert_eq!(
        std::fs::metadata(scene.join("main-0000.frames.bin")).unwrap().len(),
        4 * frame_len()
    );
    // Пауза: кадр на паузе, вторая пауза, продолжение «до паузы» и продолжение без паузы отвергаются.
    assert_refused(&scene, "NotPaused", || {
        writer.resume(BoottimeNanos::from_nanos(time_of(9)))
    });
    writer.pause(BoottimeNanos::from_nanos(time_of(8))).unwrap();
    assert_refused(&scene, "Paused", || write(&mut writer, plain_header(9)));
    assert_refused(&scene, "Paused", || writer.pause(BoottimeNanos::from_nanos(time_of(9))));
    assert_refused(&scene, "ResumedBeforePause", || {
        writer.resume(BoottimeNanos::from_nanos(time_of(8) - 1))
    });
    writer.resume(BoottimeNanos::from_nanos(time_of(10))).unwrap();
    assert_eq!(write_outcome(&mut writer, 10), written(4));
    finish_stopped(writer, &scene);

    // В сцене ровно пять кадров и ни следа отказов.
    let mut reader = open_reader(&scene);
    assert_eq!(segments_shape(&reader, MAIN), [("opened", 0, 4), ("resumed", 4, 1)]);
    assert_eq!(read_frame_bytes(&mut reader, MAIN, 3), pixels(MAIN, 8));
    assert_eq!(read_frame_bytes(&mut reader, MAIN, 4), pixels(MAIN, 10));
    assert!(verify_scene(&scene).unwrap().is_usable());
}

#[test]
fn refused_sensor_calls_write_nothing_and_do_not_poison() {
    let dir = TestDir::new("scene-refused-sensors");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..1);
    let gyro_sample = |time| scene_support::sensors::gyro_as_sample(&common::gyro_sample(time));
    let gravity_sample = |time| scene_support::sensors::gravity_as_sample(&scene_support::gravity_sample(time));
    let mut gyro = TestSensor::open(&mut writer, SensorKind::Gyroscope);
    gyro.append(&mut writer, &[gyro_sample(1_000), gyro_sample(2_000)]);
    let out_of_order_gyro = "SensorOutOfOrder { sensor: \"Синтетический гироскоп (gyro.jsonl)\"";
    assert_refused(&scene, out_of_order_gyro, || {
        gyro.try_append(&mut writer, &[gyro_sample(1_500)])
    }); // назад
    assert_refused(&scene, out_of_order_gyro, || {
        gyro.try_append(&mut writer, &[gyro_sample(2_000)])
    }); // равна
    assert_refused(&scene, out_of_order_gyro, || {
        gyro.try_append(&mut writer, &[gyro_sample(3_000), gyro_sample(2_500)])
    }); // пачка: 3 000 тоже не записана
    assert_refused(&scene, out_of_order_gyro, || {
        gyro.try_lose(&mut writer, BoottimeNanos::from_nanos(2_000), Some(4))
    });
    let mut gravity = TestSensor::open(&mut writer, SensorKind::Gravity);
    gravity.append(&mut writer, &[gravity_sample(500)]);
    assert_refused(
        &scene,
        "SensorOutOfOrder { sensor: \"Синтетическая гравитация (gravity.jsonl)\"",
        || gravity.try_append(&mut writer, &[gravity_sample(400)]),
    );
    gyro.append(&mut writer, &[gyro_sample(3_000)]);
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    let times: Vec<i64> = reader
        .gyro_lines()
        .map(|line| match line.unwrap() {
            raw_series::scene::SensorLine::Sample(sample) => sample.time.as_nanos(),
            other => panic!("лишняя строка {other:?}"),
        })
        .collect();
    assert_eq!(times, [1_000, 2_000, 3_000]);
    assert_eq!(reader.gravity_lines().count(), 1);
    assert!(verify_scene(&scene).unwrap().is_usable());
}

#[test]
fn refused_audio_and_config_calls_write_nothing_and_do_not_poison() {
    let dir = TestDir::new("scene-refused-audio-config");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..1);
    let format = audio_format();
    let header = AudioBlockHeader {
        time: BoottimeNanos::from_nanos(1_000),
        time_source: AudioTimeSource::Platform,
        frames: 10,
    };
    let block = vec![7u8; 10 * format.bytes_per_frame() as usize];
    assert_refused(&scene, "AudioNotOpened", || writer.append_audio(header, &block));
    writer.open_audio(format).unwrap();
    assert_refused(
        &scene,
        "AudioLengthMismatch { expected_bytes: 40, actual_bytes: 39 }",
        || writer.append_audio(header, &block[1..]),
    );
    writer.append_audio(header, &block).unwrap();

    writer.store_config(ConfigPart::AppSettings, "{\"fps\": 60}").unwrap();
    assert_refused(&scene, "ConfigAlreadyStored", || {
        writer.store_config(ConfigPart::AppSettings, "{}")
    });
    assert_refused(&scene, "ConfigNotJson", || {
        writer.store_config(ConfigPart::Look, "это не JSON")
    });
    assert!(!scene.join("config-look.json").exists());
    writer.store_config(ConfigPart::Look, "{\"look\":1}").unwrap(); // часть, на которой был отказ, ещё свободна
    finish_stopped(writer, &scene);

    let reader = open_reader(&scene);
    assert_eq!(reader.audio().unwrap().lines().count(), 2, "формат и один блок");
    assert_eq!(reader.config(&ConfigPart::Look).unwrap().unwrap(), b"{\"look\":1}");
    assert!(verify_scene(&scene).unwrap().is_usable());
}

#[test]
fn timestamp_slightly_back_is_allowed_only_for_the_first_frame_after_change_stream() {
    let dir = TestDir::new("scene-change-stream-time");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    for (sequence, time) in [(0, 100), (1, 200), (2, 300)] {
        write_ok(&mut writer, MAIN, header_ms(sequence, time));
    }
    writer
        .change_stream(MAIN, camera_source("3"), InterruptionCause::CameraSwitched)
        .unwrap();
    let with = |sequence, time| header_ms(sequence, time);
    let put = |writer: &mut SceneWriter, header: raw_series::scene::SceneFrameHeader| {
        writer
            .write_frame(MAIN, header, &pixels(MAIN, header.frame.sequence.0))
            .map(drop)
    };
    // Номер камеры растёт и через смену потока.
    assert_refused(&scene, "FrameOutOfOrder", || put(&mut writer, with(2, 290)));
    assert!(
        put(&mut writer, with(5, 290)).is_ok(),
        "метка новой камеры чуть раньше последней метки старой"
    );
    // Дальше метки внутри нового потока обязаны расти.
    assert_refused(&scene, "FrameOutOfOrder", || put(&mut writer, with(6, 280)));
    assert_refused(&scene, "FrameOutOfOrder", || put(&mut writer, with(5, 400)));
    assert!(put(&mut writer, with(6, 390)).is_ok());
    finish_stopped(writer, &scene);

    let mut reader = open_reader(&scene);
    assert_eq!(reader.frame_count(MAIN).unwrap(), 5);
    let times: Vec<i64> = (0..5)
        .map(|n| {
            reader
                .frame(MAIN, FrameIndex(n))
                .unwrap()
                .passport
                .sensor_timestamp
                .as_nanos()
        })
        .collect();
    assert_eq!(times, [ms(100), ms(200), ms(300), ms(290), ms(390)]);
}

#[test]
fn block_sink_gets_block_multiple_records_with_zero_tails_and_the_limit_counts_them() {
    const BLOCK: u64 = 4096;
    let dir = TestDir::new("scene-aligned");
    let scene = dir.path().join("scene");
    // Предел на два шага записи: третий кадр не помещается, хотя полезных байт в нём всего 192.
    let mut writer = sink_writer(&scene, (2 * BLOCK, u64::MAX), |_| SinkPlan::block(BLOCK as usize));
    write_plain(&mut writer, MAIN, 0..2);
    assert_eq!(write_outcome(&mut writer, 2), SceneFrameOutcome::SceneFull);
    let summary = finish_with(writer, &scene, SceneEnding::SizeLimit);
    assert_eq!(summary.counters.frames_file_bytes, 2 * BLOCK);

    let file = std::fs::read(scene.join("main-0000.frames.bin")).unwrap();
    assert_eq!(file.len() as u64, 2 * BLOCK);
    for sequence in 0..2usize {
        let record = &file[sequence * BLOCK as usize..(sequence + 1) * BLOCK as usize];
        assert_eq!(record[..frame_len() as usize], pixels(MAIN, sequence as u64)[..]);
        assert!(
            record[frame_len() as usize..].iter().all(|byte| *byte == 0),
            "хвост шага — нули"
        );
    }
    let mut reader = open_reader(&scene);
    assert_eq!(read_frame_bytes(&mut reader, MAIN, 1), pixels(MAIN, 1));
    assert_eq!(reader.segments(MAIN).unwrap()[0].frames_file_bytes, 2 * BLOCK);
}

#[test]
fn later_segment_without_alignment_requirement_keeps_the_previous_record_step() {
    const BLOCK: u64 = 4096;
    let dir = TestDir::new("scene-alignment-relaxed");
    let scene = dir.path().join("scene");
    let first_only = |name: &str| match name.starts_with("main-0000") {
        true => SinkPlan::block(BLOCK as usize),
        false => SinkPlan::default(),
    };
    let mut writer = sink_writer(&scene, (u64::MAX, 2 * BLOCK), first_only);
    write_plain(&mut writer, MAIN, 0..5);
    finish_stopped(writer, &scene);

    let mut reader = open_reader(&scene);
    assert_eq!(
        segments_shape(&reader, MAIN),
        [("opened", 0, 2), ("size-limit", 2, 2), ("size-limit", 4, 1)]
    );
    // Второй файл открылся без требований, но пишется шагом первого: поток один и тот же.
    let second = std::fs::read(scene.join("main-0001.frames.bin")).unwrap();
    assert_eq!(second.len() as u64, 2 * BLOCK);
    assert_eq!(
        second[frame_len() as usize..BLOCK as usize],
        vec![0u8; (BLOCK - frame_len()) as usize][..]
    );
    for sequence in 0..5 {
        assert_eq!(read_frame_bytes(&mut reader, MAIN, sequence), pixels(MAIN, sequence));
    }
}

#[test]
fn later_segment_requiring_more_alignment_is_refused_and_poisons_the_writer() {
    let dir = TestDir::new("scene-alignment-grows");
    let scene = dir.path().join("scene");
    let stricter = |name: &str| SinkPlan::block(if name.starts_with("main-0000") { 512 } else { 4096 });
    // Шаг записи первого файла — 512 Б; два шага на файл, третий кадр требует нового файла.
    let mut writer = sink_writer(&scene, (u64::MAX, 1024), stricter);
    write_plain(&mut writer, MAIN, 0..2);
    let error = writer
        .write_frame(MAIN, plain_header(2), &pixels(MAIN, 2))
        .expect_err("новый файл строже");
    assert!(
        matches!(
            error,
            SceneWriteError::SegmentAlignmentChanged {
                required: 4096,
                used: 512,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(matches!(
        writer.write_frame(MAIN, plain_header(3), &pixels(MAIN, 3)),
        Err(SceneWriteError::Poisoned)
    ));
    assert_eq!(writer.counters().written, 2);
    let _summary = finish_with(
        writer,
        &scene,
        SceneEnding::WriteFailed {
            message: error.to_string(),
        },
    );
    let mut reader = open_reader(&scene);
    assert_eq!(reader.frame_count(MAIN).unwrap(), 2);
    assert_eq!(read_frame_bytes(&mut reader, MAIN, 1), pixels(MAIN, 1));
}

#[test]
fn failed_storage_sync_still_closes_the_scene_and_is_recorded_everywhere() {
    for (fail_sync, expected_state) in [(false, "synced"), (true, "failed")] {
        let dir = TestDir::new("scene-sync");
        let scene = dir.path().join("scene");
        let sink_plan = move |_: &str| {
            if fail_sync {
                SinkPlan::failing_sync()
            } else {
                SinkPlan::default()
            }
        };
        let mut writer = sink_writer(&scene, (u64::MAX, u64::MAX), sink_plan);
        write_plain(&mut writer, MAIN, 0..2);
        let summary = finish_with(writer, &scene, SceneEnding::Stopped);
        assert_eq!(summary.counters.written, 2);
        match (&summary.data_sync, fail_sync) {
            (DataSync::Synced, false) => {}
            (DataSync::Failed { message }, true) => assert!(message.contains("sync"), "{message}"),
            other => panic!("неожиданный итог сброса: {other:?}"),
        }
        let manifest = manifest_json(&scene);
        assert_eq!(manifest["data_sync"]["state"], expected_state);
        assert_eq!(manifest["outcome"]["state"], "ended", "сцена закрыта и при сбое сброса");
        let report = verify_scene(&scene).unwrap();
        let warned = report
            .warnings
            .iter()
            .any(|warning| matches!(warning, SceneVerifyWarning::DataNotSynced { .. }));
        assert_eq!(warned, fail_sync, "{:?}", report.warnings);
        assert!(report.is_usable(), "сброс не удался — это предупреждение, а не порча");
    }
}

#[test]
fn missing_or_unsafe_journal_closes_the_scene_with_a_missing_link() {
    let dir = TestDir::new("scene-journal");
    // Настоящие файлы за пределами каталога сцены: путь с «..» нашёл бы их, если бы имя не проверялось.
    std::fs::write(dir.path().join("x"), "чужой файл").unwrap();
    std::fs::create_dir(dir.path().join("scene-sub")).unwrap();
    let in_directory = |name: &str| JournalAtClosing::InSceneDirectory {
        file_name: name.to_owned(),
    };
    let absolute_foreign = dir.path().join("x").display().to_string();
    let cases = [
        JournalAtClosing::Missing {
            reason: "журнал не создан".to_owned(),
        },
        in_directory("../x"),
        in_directory("scene-sub/../x"),
        in_directory(&absolute_foreign),
        in_directory("нет-такого.jsonl"),
    ];
    for (number, journal) in cases.into_iter().enumerate() {
        let scene = dir.path().join(format!("scene-{number}"));
        let mut writer = open_main(&scene);
        write_plain(&mut writer, MAIN, 0..2);
        let closing = SceneClosing {
            ending: SceneEnding::Stopped,
            end_facts: facts(),
            journal: journal.clone(),
            reader_pool_exhaustions: 0,
        };
        let summary = writer.finish(closing).expect("сцена закрывается и без журнала");
        assert!(
            matches!(summary.journal, JournalLink::Missing { .. }),
            "{journal:?}: {:?}",
            summary.journal
        );
        if let (JournalAtClosing::Missing { reason }, JournalLink::Missing { reason: stored }) =
            (&journal, &summary.journal)
        {
            assert_eq!(stored, reason);
        }
        let reader = open_reader(&scene);
        assert_eq!(reader.journal_path().unwrap(), None);
        assert_eq!(reader.frame_count(MAIN).unwrap(), 2);
        assert!(matches!(reader.completion(), SceneCompletion::Ended { .. }));
        let report = verify_scene(&scene).unwrap();
        assert!(
            matches!(report.problems.as_slice(), [SceneProblem::JournalMissing { .. }]),
            "{journal:?}: {:?}",
            report.problems
        );
        let manifest = manifest_json(&scene);
        assert_eq!(manifest["journal"]["state"], "missing");
        assert!(
            manifest["files"]
                .as_array()
                .unwrap()
                .iter()
                .all(|seal| seal["name"] != "x")
        );
    }
}

#[test]
fn linked_journal_carries_name_length_and_checksum_and_the_scene_id() {
    let dir = TestDir::new("scene-journal-linked");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..1);
    let summary = finish_with(writer, &scene, SceneEnding::Stopped);
    let journal_bytes = std::fs::read(scene.join(JOURNAL_NAME)).unwrap();
    let JournalLink::Linked { file } = &summary.journal else {
        panic!("журнал не привязан: {:?}", summary.journal)
    };
    assert_eq!(
        (file.name.as_str(), file.bytes),
        (JOURNAL_NAME, journal_bytes.len() as u64)
    );
    assert_eq!(file.crc32c.0, crc32c(&journal_bytes));
    let reader = open_reader(&scene);
    assert_eq!(reader.journal_path().unwrap(), Some(scene.join(JOURNAL_NAME)));
    assert_eq!(reader.facts().scene_id, "20261217-test");
    assert_eq!(manifest_json(&scene)["scene_id"], "20261217-test");
}

#[test]
fn create_in_a_directory_with_a_scene_or_a_series_fails_without_touching_it() {
    let dir = TestDir::new("scene-exists");
    // Занята сценой.
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_plain(&mut writer, MAIN, 0..2);
    finish_stopped(writer, &scene);
    let before = snapshot(&scene);
    let error = SceneWriter::create(&scene, unlimited_start()).expect_err("каталог занят");
    assert!(
        matches!(&error, SceneWriteError::AlreadyExists { directory } if directory == &scene),
        "{error:?}"
    );
    assert_eq!(snapshot(&scene), before);
    assert_eq!(open_reader(&scene).frame_count(MAIN).unwrap(), 2);

    // Занят серией версии 1.
    let series = dir.path().join("series");
    let mut series_writer = SeriesWriter::create(&series, default_start("old-series")).unwrap();
    series_writer.write_frame(header_for(0), &buffer_for(0)).unwrap();
    let _summary = series_writer.finish(series_closing()).unwrap();
    let before = snapshot(&series);
    let error = SceneWriter::create(&series, unlimited_start()).expect_err("каталог серии занят");
    assert!(matches!(error, SceneWriteError::AlreadyExists { .. }), "{error:?}");
    assert_eq!(snapshot(&series), before, "серия не тронута");
    assert!(SeriesReader::open(&series).is_ok());
}

#[test]
fn manifest_during_recording_says_in_progress_and_the_unfinished_scene_reads() {
    let dir = TestDir::new("scene-in-progress");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    assert_eq!(
        manifest_json(&scene)["outcome"]["state"],
        "in_progress",
        "сразу после создания"
    );
    write_plain(&mut writer, MAIN, 0..2);
    let manifest = manifest_json(&scene);
    assert_eq!(manifest["outcome"]["state"], "in_progress", "по ходу записи");
    assert_eq!(manifest["data_sync"]["state"], "not_finished");
    let reader: SceneReader = open_reader(&scene);
    assert_eq!(reader.completion(), &SceneCompletion::AbandonedWithoutOutcome);
    assert_eq!(reader.frame_count(MAIN).unwrap(), 2);

    finish_stopped(writer, &scene);
    let manifest = manifest_json(&scene);
    assert_eq!(manifest["outcome"]["state"], "ended");
    assert_eq!(manifest["data_sync"]["state"], "synced");
}
