//! Потери и сбои: каждая названа в журнале серии, записанное читается, кадры возвращены камере.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use raw_series::{CameraLostFrames, InterruptionCause, SeriesOrigin, SeriesOutcome, SkipReason, verify};
use raw_series_recorder::{
    BeginOutcome, GyroTailState, LastSeries, RecorderStatus, RegionPlan, SeriesRequest, SeriesResult, SeriesTarget,
    UnavailableReason,
};

fn request(target: SeriesTarget) -> SeriesRequest {
    SeriesRequest {
        origin: SeriesOrigin::Shutter,
        target,
        regions: RegionPlan::FullFrame,
    }
}

fn by_frames(count: u32) -> SeriesTarget {
    SeriesTarget::ByFrames(NonZeroU32::new(count).expect("кадров больше нуля"))
}

fn closed_summary(last: &LastSeries) -> &raw_series::SeriesSummary {
    match &last.result {
        SeriesResult::Closed(summary) => summary,
        SeriesResult::CloseFailed { message } => panic!("манифест не закрыт: {message}"),
    }
}

/// Серия с неуспешным исходом по замыслу «не годна для стенда» (`OutcomeNotSuccessful`), но файлы целы:
/// других нарушений проверка найти не должна.
fn assert_intact_apart_from_outcome(last: &LastSeries) {
    let report = verify(&last.directory).expect("проверка");
    assert!(
        matches!(
            report.problems.as_slice(),
            [raw_series::VerifyProblem::OutcomeNotSuccessful { .. }]
        ),
        "кроме неуспешного исхода нарушений быть не должно: {:?}",
        report.problems
    );
}

/// Все записанные кадры читаются и равны тому, что отдала камера.
fn assert_written_frames_intact(reader: &mut raw_series::SeriesReader) {
    for index in 0..reader.written_frames().len() as u64 {
        let frame = Rig::read_frame(reader, index);
        let camera_frame = frame_of(frame.passport.sensor_timestamp);
        assert_eq!(
            frame.regions[0].bytes,
            bytes_of_frame(camera_frame),
            "кадр {camera_frame} цел"
        );
    }
}

#[test]
fn queue_overflow_is_named_per_frame_and_counters_add_up() {
    // Очередь на 3 кадра, порт чтения заперт: рекордер держит первый кадр, три стоят в очереди,
    // остальные восемь не помещаются и должны стать названными пропусками.
    let rig = Rig::with_options(
        "overflow",
        RigOptions {
            queue_depth: 3,
            ..RigOptions::default()
        },
    );
    rig.gate.close();
    rig.gate.allow(1); // единственное разрешение уйдёт на пробное чтение раскладки при начале серии
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(12))) else {
        panic!("серия не началась");
    };
    let first_camera_frame = rig.offered.load(Ordering::SeqCst) - 1;
    for _ in 0..11 {
        rig.offer_next_frame();
    }
    wait_for("весь брак очереди назван потоком", || {
        rig.stream.counters().lossless_defects == 8
    });
    rig.gate.open_for_good();

    let (last, mut reader) = rig.finished_series();
    let summary = closed_summary(&last);
    assert_eq!(summary.outcome, SeriesOutcome::CompletedWithSkips);
    assert_eq!(summary.counters.written, 4, "кадр в руках и три из очереди");
    assert_eq!(summary.counters.skipped.get(&SkipReason::QueueOverflow), Some(&8));
    assert_eq!(summary.counters.skipped_total(), 8, "других причин нет");

    let written: BTreeSet<u64> = reader.written_frames().iter().map(|frame| frame.sequence.0).collect();
    let skipped: BTreeSet<u64> = reader
        .skipped_frames()
        .iter()
        .map(|frame| frame.sequence.expect("брак очереди знает номер кадра").0)
        .collect();
    assert!(
        written.is_disjoint(&skipped),
        "кадр не может быть и записан, и пропущен"
    );
    let accounted: BTreeSet<u64> = written.union(&skipped).copied().collect();
    let expected: BTreeSet<u64> = (first_camera_frame..first_camera_frame + 12).collect();
    assert_eq!(
        accounted, expected,
        "каждый из 12 кадров окна либо записан, либо назван пропуском"
    );
    assert_written_frames_intact(&mut reader);
    assert!(verify(&last.directory).expect("проверка").is_usable());
    rig.assert_no_leaked_leases();
}

#[test]
fn stream_restart_mid_series_ends_it_as_camera_interrupted_and_keeps_written_frames() {
    let rig = Rig::new("restart");
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(1000))) else {
        panic!("серия не началась");
    };
    rig.offer_frames_paced(5);
    rig.wait_for_handled(6);
    rig.advance_gyro_to(timestamp_of(rig.offered.load(Ordering::SeqCst)).as_nanos());
    // Смена камеры или перезапуск сессии: новый поток поверх идущего.
    rig.producer.begin_stream(Arc::clone(&rig.passport));

    let (last, mut reader) = rig.finished_series();
    let summary = closed_summary(&last);
    assert_eq!(
        summary.outcome,
        SeriesOutcome::CameraInterrupted {
            cause: InterruptionCause::StreamRestarted
        }
    );
    assert_eq!(summary.counters.written, 6);
    assert_eq!(summary.counters.interruptions, 1);
    assert_eq!(reader.interruptions().len(), 1);
    assert_eq!(reader.interruptions()[0].cause, InterruptionCause::StreamRestarted);
    assert_written_frames_intact(&mut reader);
    assert_intact_apart_from_outcome(&last);
    rig.assert_no_leaked_leases();
}

#[test]
fn ended_stream_is_reported_as_camera_disconnected() {
    let rig = Rig::new("ended");
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(1000))) else {
        panic!("серия не началась");
    };
    rig.offer_frames_paced(2);
    rig.wait_for_handled(3);
    rig.advance_gyro_to(timestamp_of(rig.offered.load(Ordering::SeqCst)).as_nanos());
    rig.producer.end_stream(rig.epoch);
    let (last, _) = rig.finished_series();
    assert_eq!(
        closed_summary(&last).outcome,
        SeriesOutcome::CameraInterrupted {
            cause: InterruptionCause::CameraDisconnected
        }
    );
    rig.assert_no_leaked_leases();
}

#[test]
fn camera_that_goes_silent_without_notice_ends_the_series_as_interrupted() {
    let rig = Rig::new("stall");
    let BeginOutcome::Started(_) =
        rig.begin_with_first_frame(request(SeriesTarget::ByDuration(Duration::from_secs(3600))))
    else {
        panic!("серия не началась");
    };
    rig.offer_frames_paced(3);
    rig.advance_gyro_to(timestamp_of(rig.offered.load(Ordering::SeqCst)).as_nanos());
    // Кадров больше нет и события тоже: по меткам сенсора серия не кончилась бы никогда.
    let (last, mut reader) = rig.finished_series();
    let summary = closed_summary(&last);
    assert!(
        matches!(
            summary.outcome,
            SeriesOutcome::CameraInterrupted {
                cause: InterruptionCause::Other { .. }
            }
        ),
        "{:?}",
        summary.outcome
    );
    assert_written_frames_intact(&mut reader);
    rig.assert_no_leaked_leases();
}

#[test]
fn not_enough_space_refuses_without_files_returns_the_frame_and_leaves_recorder_usable() {
    let rig = Rig::with_options(
        "no-space",
        RigOptions {
            free_space_bytes: 50_000,
            ..RigOptions::default()
        },
    );
    let outcome = rig.begin_with_first_frame(request(by_frames(20)));
    assert_eq!(
        outcome,
        BeginOutcome::NotEnoughSpace {
            free_bytes: 50_000,
            // Серия целиком плюс запас из конфига теста (1000 Б).
            needed_bytes: 20 * BUFFER_BYTES as u64 + 1_000,
        }
    );
    assert!(rig.root.entries().is_empty(), "каталога серии нет");
    assert_eq!(rig.recorder.status(), RecorderStatus::Idle { last: None });
    rig.assert_no_leaked_leases();
    // Приём выключен: кадры после отказа в очередь рекордера не копятся.
    let queued_after_refusal = rig.stream.counters().lossless_frames_queued;
    for _ in 0..3 {
        rig.offer_next_frame();
    }
    assert_eq!(rig.stream.counters().lossless_frames_queued, queued_after_refusal);
    rig.assert_no_leaked_leases();

    // Состояние не испорчено: после освобождения места серия начинается.
    rig.free_space.store(10 * 1024 * 1024 * 1024, Ordering::SeqCst);
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(3))) else {
        panic!("после освобождения места серия обязана начаться");
    };
    rig.feed_until_idle(100);
    let (last, _) = rig.finished_series();
    assert_eq!(closed_summary(&last).outcome, SeriesOutcome::Completed);
}

#[test]
fn space_running_out_mid_series_ends_as_out_of_space_and_keeps_written_frames() {
    // Накопитель вмещает ровно три кадра: четвёртая запись падает с StorageFull.
    let rig = Rig::with_options(
        "disk-full",
        RigOptions {
            storage: Arc::new(LimitedStorage {
                limit_bytes: 3 * BUFFER_BYTES as u64 + 100,
            }),
            ..RigOptions::default()
        },
    );
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(10))) else {
        panic!("серия не началась");
    };
    rig.feed_until_idle(200);
    let (last, mut reader) = rig.finished_series();
    let summary = closed_summary(&last);
    assert_eq!(summary.outcome, SeriesOutcome::OutOfSpace);
    assert_eq!(summary.counters.written, 3);
    assert_eq!(
        last.gyro_tail,
        GyroTailState::NotWaited,
        "писатель отравлен, хвост не ждём"
    );
    assert_eq!(reader.written_frames().len(), 3);
    assert_written_frames_intact(&mut reader);
    assert_intact_apart_from_outcome(&last);
    rig.assert_no_leaked_leases();
}

#[test]
fn storage_that_cannot_sync_never_yields_a_completed_series() {
    let rig = Rig::with_options(
        "sync-fails",
        RigOptions {
            storage: Arc::new(SyncFailingStorage),
            ..RigOptions::default()
        },
    );
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(4))) else {
        panic!("серия не началась");
    };
    rig.feed_until_idle(200);
    let (last, reader) = rig.finished_series();
    // Итог не подтверждён носителем: рекордер сообщает «манифест с итогом не записан», а не «завершена».
    let SeriesResult::CloseFailed { message } = &last.result else {
        panic!("ждали CloseFailed, получено {:?}", last.result);
    };
    assert!(message.contains("fsync"), "сообщение: {message}");
    assert!(
        matches!(reader.manifest().outcome, SeriesOutcome::WriteFailed { .. }),
        "на диске: {:?}",
        reader.manifest().outcome
    );
    rig.assert_no_leaked_leases();
}

#[test]
fn unreadable_buffer_is_named_as_skip_and_the_series_continues() {
    let rig = Rig::new("unreadable");
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(8))) else {
        panic!("серия не началась");
    };
    // Номер кадра потока совпадает с числом отданных кадров до него.
    let first_camera_frame = rig.offered.load(Ordering::SeqCst) - 1;
    let broken_frame = first_camera_frame + 3;
    rig.failing_sequences.lock().expect("замок").insert(broken_frame);
    rig.feed_until_idle(200);

    let (last, mut reader) = rig.finished_series();
    let summary = closed_summary(&last);
    assert_eq!(summary.outcome, SeriesOutcome::CompletedWithSkips);
    assert_eq!(summary.counters.written, 7);
    assert_eq!(summary.counters.skipped.get(&SkipReason::BufferReadFailed), Some(&1));
    assert_eq!(reader.skipped_frames().len(), 1);
    assert_eq!(
        reader.skipped_frames()[0].sequence.map(|sequence| sequence.0),
        Some(broken_frame)
    );
    assert_eq!(reader.skipped_frames()[0].reason, SkipReason::BufferReadFailed);
    let written: Vec<u64> = reader.written_frames().iter().map(|frame| frame.sequence.0).collect();
    assert!(!written.contains(&broken_frame));
    assert_eq!(written.len(), 7, "остальные кадры записаны, серия не остановилась");
    assert_written_frames_intact(&mut reader);
    rig.assert_no_leaked_leases();
}

#[test]
fn port_error_after_the_frame_was_written_does_not_duplicate_it_as_a_skip() {
    let rig = Rig::new("error-after-visit");
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(6))) else {
        panic!("серия не началась");
    };
    let first_camera_frame = rig.offered.load(Ordering::SeqCst) - 1;
    let doubtful_frame = first_camera_frame + 2;
    rig.error_after_visit_sequences
        .lock()
        .expect("замок")
        .insert(doubtful_frame);
    rig.feed_until_idle(200);

    let (last, reader) = rig.finished_series();
    let summary = closed_summary(&last);
    // Кадр записан (байты ушли в файл), значит пропуском он быть не может: иначе он и в `written`, и в `skipped`.
    assert_eq!(summary.outcome, SeriesOutcome::Completed);
    assert_eq!(summary.counters.written, 6);
    assert!(summary.counters.skipped.is_empty(), "{:?}", summary.counters.skipped);
    assert!(reader.skipped_frames().is_empty());
    let written: Vec<u64> = reader.written_frames().iter().map(|frame| frame.sequence.0).collect();
    assert!(written.contains(&doubtful_frame), "кадр остался записанным");
    rig.assert_no_leaked_leases();
}

#[test]
fn panic_while_writing_a_frame_ends_the_series_and_still_returns_the_lease() {
    let rig = Rig::new("panic");
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(50))) else {
        panic!("серия не началась");
    };
    let first_camera_frame = rig.offered.load(Ordering::SeqCst) - 1;
    rig.panic_on_sequence.store(first_camera_frame + 2, Ordering::SeqCst);
    rig.feed_until_idle(200);
    let (last, mut reader) = rig.finished_series();
    let summary = closed_summary(&last);
    assert!(
        matches!(summary.outcome, SeriesOutcome::WriteFailed { .. }),
        "паника записи — исход WriteFailed, не зависание: {:?}",
        summary.outcome
    );
    assert_eq!(summary.counters.written, 2, "кадры до паники записаны");
    assert_written_frames_intact(&mut reader);
    rig.assert_no_leaked_leases();
    // Рекордер жив: следующая серия идёт.
    rig.panic_on_sequence.store(u64::MAX, Ordering::SeqCst);
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(3))) else {
        panic!("после паники рекордер обязан работать");
    };
    rig.feed_until_idle(100);
    let (second, _) = rig.finished_series();
    assert_eq!(closed_summary(&second).outcome, SeriesOutcome::Completed);
}

#[test]
fn no_first_frame_means_unavailable_and_idle_recorder() {
    let rig = Rig::new("no-frame");
    let outcome = rig.recorder.begin(request(by_frames(5)));
    assert!(
        matches!(
            outcome,
            BeginOutcome::Unavailable(UnavailableReason::NoFrameArrived { waited }) if waited >= Duration::from_millis(400)
        ),
        "{outcome:?}"
    );
    assert_eq!(rig.recorder.status(), RecorderStatus::Idle { last: None });
    assert!(rig.root.entries().is_empty());
}

#[test]
fn pool_exhaustion_counter_reaches_the_series_without_a_camera_loss() {
    let rig = Rig::new("pool-exhausted");
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(6))) else {
        panic!("серия не началась");
    };
    rig.offer_frames_paced(2);
    // Здесь только сигнал «reader упёрся в предел пула» (`note_pool_exhausted` растит счётчик), кадр
    // ничем не задерживается: тест держит то, что счётчик доходит до серии и манифеста и не
    // превращается в потерю камеры. Настоящую задержку кадра в очереди reader-а (кадр приходит позже
    // со своей меткой) проверяет `camera-android`:
    // `reader_drain_stream_tests::pool_exhaustion_delays_a_frame_but_the_stream_counts_no_camera_loss`.
    rig.producer.note_pool_exhausted(rig.epoch);
    rig.feed_until_idle(100);
    let (last, reader) = rig.finished_series();
    assert_eq!(
        last.reader_pool_exhaustions, 1,
        "исчерпание за серию, разность счётчиков"
    );
    assert_eq!(last.camera_lost_frames, CameraLostFrames::Counted(0), "кадр не потерян");
    assert_eq!(reader.written_frames().len(), 6, "все кадры серии записаны");
    // Те же числа видны читателю серии: они лежат в счётчиках манифеста на диске.
    let report = verify(&last.directory).expect("серия читается");
    assert_eq!(report.reader_pool_exhaustions, 1);
    assert_eq!(report.camera_lost_frames, CameraLostFrames::Counted(0));
    assert!(
        report.timestamps.gaps.is_empty(),
        "в метках нет дыр: {:?}",
        report.timestamps
    );
    assert!(report.is_usable(), "проблемы: {:?}", report.problems);
}

/// В итог серии идут только потери МЕЖДУ её кадрами: дыра до первого кадра серии (даже после команды
/// `begin`) и дыра после последнего кадра окна (перед кадром, который серию закрыл) — не её. Это то же,
/// что видит офлайн-проверка по меткам самой серии (`TimestampGaps`), и числа совпадают по кадрам.
/// Сверка с офлайн-проверкой честна только в серии без названных пропусков (офлайн смотрит на записанные
/// кадры, и пропуск рекордера выглядел бы для него дырой) и с опорой темпа потока, набранной до серии
/// (в первые кадры эпохи поток дыры не судит).
#[test]
fn only_camera_losses_between_the_frames_of_the_series_count_for_it() {
    let rig = Rig::new("losses-window");
    // До серии: опора темпа набрана, reader однажды упёрся в предел пула (исчерпание до серии — не её).
    for _ in 0..5 {
        rig.offer_next_frame();
    }
    rig.producer.note_pool_exhausted(rig.epoch);
    // Дыра в 2 кадра прямо перед первым кадром серии: кадр, открывший серию, придёт уже после `begin`.
    rig.skip_camera_frames(2);
    let window = Duration::from_nanos(10 * FRAME_STEP_NANOS as u64);
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(SeriesTarget::ByDuration(window))) else {
        panic!("серия не началась");
    };
    // Внутри окна (10 шагов от первого кадра): 4 кадра, дыра в 1 кадр, ещё 4 кадра — последний кадр окна.
    rig.offer_frames_paced(4);
    rig.skip_camera_frames(1);
    rig.offer_frames_paced(4);
    // Дыра в 2 кадра после последнего кадра окна: следующий кадр уже за границей и закрывает серию.
    rig.skip_camera_frames(2);
    rig.feed_until_idle(100);
    let (last, reader) = rig.finished_series();

    assert!(
        rig.stream.camera_losses().lost_frames >= 5,
        "поток увидел все три дыры: {:?}",
        rig.stream.camera_losses()
    );
    assert_eq!(
        last.camera_lost_frames,
        CameraLostFrames::Counted(1),
        "в серии — только дыра между её кадрами"
    );
    assert_eq!(last.reader_pool_exhaustions, 0, "исчерпание было до серии");
    assert_eq!(reader.written_frames().len(), 9, "1 + 4 + 4 кадра окна");
    // Офлайн-проверка тем же правилом по меткам серии видит ту же потерю — по числу кадров.
    let report = verify(&last.directory).expect("серия читается");
    let offline_missing: u64 = report.timestamps.gaps.iter().map(|gap| gap.missing_frames).sum();
    assert_eq!(offline_missing, 1, "дыры офлайн: {:?}", report.timestamps.gaps);
    assert_eq!(report.camera_lost_frames, CameraLostFrames::Counted(offline_missing));
}

#[test]
fn a_camera_loss_before_a_frame_that_overflowed_the_queue_still_counts_for_the_series() {
    // Очередь на 3 кадра, порт чтения заперт. Кадр после дыры камеры не влез в очередь и стал пропуском
    // `QueueOverflow`: до рекордера он дошёл только событием брака, но дыра перед ним — внутри серии.
    let rig = Rig::with_options(
        "overflow-after-hole",
        RigOptions {
            queue_depth: 3,
            ..RigOptions::default()
        },
    );
    for _ in 0..5 {
        rig.offer_next_frame();
    }
    rig.gate.close();
    rig.gate.allow(1); // единственное разрешение уйдёт на пробное чтение раскладки при начале серии
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(6))) else {
        panic!("серия не началась");
    };
    for _ in 0..3 {
        rig.offer_next_frame();
    }
    rig.skip_camera_frames(1);
    rig.offer_next_frame();
    wait_for(
        "кадр после дыры стал браком очереди",
        || rig.stream.counters().lossless_defects == 1,
    );
    rig.gate.open_for_good();
    rig.feed_until_idle(100);

    let (last, _) = rig.finished_series();
    assert_eq!(
        closed_summary(&last).counters.skipped.get(&SkipReason::QueueOverflow),
        Some(&1)
    );
    assert_eq!(last.camera_lost_frames, CameraLostFrames::Counted(1));
    rig.assert_no_leaked_leases();
}

#[test]
fn frames_the_camera_never_delivered_are_counted_as_camera_losses() {
    let rig = Rig::new("camera-loss");
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(by_frames(10))) else {
        panic!("серия не началась");
    };
    rig.offer_frames_paced(4);
    // Камера не донесла два кадра (HAL потерял буферы): их меток поток не увидит никогда.
    rig.skip_camera_frames(2);
    rig.feed_until_idle(100);
    let (last, reader) = rig.finished_series();
    assert_eq!(last.camera_lost_frames, CameraLostFrames::Counted(2));
    assert_eq!(
        last.reader_pool_exhaustions, 0,
        "исчерпаний не было — счётчики не смешаны"
    );
    assert_eq!(reader.written_frames().len(), 10);
    let report = verify(&last.directory).expect("серия читается");
    assert_eq!(report.camera_lost_frames, CameraLostFrames::Counted(2));
    assert!(
        report
            .warnings
            .contains(&raw_series::verify::VerifyWarning::CameraLostFrames { frames: 2 }),
        "предупреждения: {:?}",
        report.warnings
    );
    // Офлайн-проверка тем же правилом видит ту же дыру в записанных метках, и тем же числом кадров.
    assert_eq!(report.timestamps.gaps.len(), 1);
    assert_eq!(report.timestamps.gaps[0].missing_frames, 2);
    assert!(
        report.is_usable(),
        "потеря камеры годность не отнимает: {:?}",
        report.problems
    );
}
