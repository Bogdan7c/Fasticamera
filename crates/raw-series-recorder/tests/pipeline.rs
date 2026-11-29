//! Конвейер записи из двух стадий (копия кадра + CRC в потоке рекордера, запись ячейки на флеш в
//! отдельном потоке), проверенный на настоящем потоке кадров: настоящая очередь, лизинги, писатель и
//! читатель серии; подставные — только камера, порт чтения и накопитель с управляемой скоростью.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod common;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::*;
use raw_series::{FrameEvent, SeriesOrigin, SeriesOutcome, SkipReason, VerifyProblem, verify};
use raw_series_recorder::{BeginOutcome, LastSeries, RegionPlan, SeriesRequest, SeriesResult, SeriesTarget};

fn request(frames: u32) -> SeriesRequest {
    SeriesRequest {
        origin: SeriesOrigin::Shutter,
        target: SeriesTarget::ByFrames(NonZeroU32::new(frames).expect("кадров больше нуля")),
        regions: RegionPlan::FullFrame,
    }
}

fn closed_summary(last: &LastSeries) -> &raw_series::SeriesSummary {
    match &last.result {
        SeriesResult::Closed(summary) => summary,
        SeriesResult::CloseFailed { message } => panic!("манифест не закрыт: {message}"),
    }
}

fn rig_with(label: &str, storage: Arc<ScriptedStorage>, queue_depth: usize, staging_slots: usize) -> Rig {
    Rig::with_options(
        label,
        RigOptions {
            queue_depth,
            storage,
            staging_slots,
            ..RigOptions::default()
        },
    )
}

/// События журнала серии по порядку строк.
fn journal_events(last: &LastSeries) -> Vec<FrameEvent> {
    std::fs::read_to_string(last.directory.join("frames.jsonl"))
        .expect("журнал")
        .lines()
        .map(|line| serde_json::from_str(line).expect("строка журнала"))
        .collect()
}

/// Все записанные кадры читаются (CRC сходится) и равны тому, что отдала камера.
fn assert_written_frames_equal_camera_bytes(last: &LastSeries) {
    let mut reader = raw_series::SeriesReader::open(&last.directory).expect("читается");
    let count = reader.written_frames().len() as u64;
    for index in 0..count {
        let frame = Rig::read_frame(&mut reader, index);
        let camera_frame = frame_of(frame.passport.sensor_timestamp);
        assert_eq!(
            frame.regions[0].bytes,
            bytes_of_frame(camera_frame),
            "кадр {camera_frame}"
        );
    }
}

#[test]
fn camera_gets_frames_back_before_the_slow_flash_has_written_them() {
    // Запись на флеш заперта: ни один кадр ещё не записан. Конвейер обязан уже скопировать кадры
    // в ячейки и вернуть буферы камеры (в последовательной схеме лизинг висел бы до конца записи).
    let gate = WriteGate::closed();
    let (storage, probe) = ScriptedStorage::new(SinkBehavior {
        gate: Some(Arc::clone(&gate)),
        ..SinkBehavior::default()
    });
    let rig = rig_with("pipeline-release", storage, 8, 4);
    let _open_on_exit = OpenGateOnDrop(Arc::clone(&gate));
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(4)) else {
        panic!("серия не началась");
    };
    // Первый кадр серии камера отдала в `begin`; ещё три — в ячейки (четыре ячейки в пуле).
    for _ in 0..3 {
        rig.offer_next_frame();
    }
    // Чтений: одно на раскладку буфера при `begin` и по одному на каждый из четырёх кадров серии.
    wait_for(
        "четыре кадра серии скопированы в ячейки",
        || rig.reads.load(Ordering::SeqCst) >= 5,
    );
    while rig.poll_viewfinder() {}

    assert_eq!(probe.finished.load(Ordering::SeqCst), 0, "флеш ещё ничего не записал");
    let counters = rig.stream.counters();
    assert!(
        counters.frames_outstanding <= 1,
        "камере вернули буферы до записи на флеш: {counters:?}"
    );

    gate.open();
    let (last, _) = rig.finished_series();
    let summary = closed_summary(&last);
    assert_eq!(summary.outcome, SeriesOutcome::Completed);
    assert_eq!(summary.counters.written, 4);
    assert_written_frames_equal_camera_bytes(&last);
    assert!(verify(&last.directory).expect("проверка").is_usable());
    rig.assert_no_leaked_leases();
}

#[test]
fn slow_flash_plus_slow_copy_keep_up_with_the_camera_without_skips() {
    // Копия 5 мс + запись 17 мс = 22 мс на кадр при кадрах каждые 20 мс: последовательная схема не
    // успевает (очередь на 4 кадра переполнилась бы), конвейер держит max(5, 17) = 17 мс.
    const FRAMES: u32 = 120;
    const FRAME_INTERVAL: Duration = Duration::from_millis(20);
    let (storage, _) = ScriptedStorage::new(SinkBehavior {
        write_delay: Duration::from_millis(17),
        ..SinkBehavior::default()
    });
    let rig = rig_with("pipeline-throughput", storage, 4, 4);
    rig.port_delay_micros.store(5_000, Ordering::SeqCst);
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(FRAMES)) else {
        panic!("серия не началась");
    };
    // Камера идёт по своим часам и никого не ждёт.
    let started = Instant::now();
    let mut offered_in_series = 0u32;
    while offered_in_series < FRAMES + 8
        && !matches!(rig.recorder.status(), raw_series_recorder::RecorderStatus::Idle { .. })
    {
        rig.offer_next_frame();
        rig.poll_viewfinder();
        offered_in_series += 1;
        let due = started + FRAME_INTERVAL * offered_in_series;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    let (last, _) = rig.finished_series();
    let summary = closed_summary(&last);
    assert_eq!(
        summary.counters.skipped_total(),
        0,
        "пропусков быть не должно: {:?}",
        summary.counters
    );
    assert_eq!(summary.counters.written, u64::from(FRAMES));
    assert_eq!(summary.outcome, SeriesOutcome::Completed);
    assert_written_frames_equal_camera_bytes(&last);
    rig.assert_no_leaked_leases();
}

#[test]
fn skip_and_interruption_land_in_the_journal_in_order_of_occurrence() {
    // Флеш медленный: когда рекордер называет пропуск кадра 3 и прерывание, кадры 0..2 ещё пишутся.
    // Журнал обязан идти в порядке наступления событий.
    let (storage, _) = ScriptedStorage::new(SinkBehavior {
        write_delay: Duration::from_millis(15),
        ..SinkBehavior::default()
    });
    let rig = rig_with("pipeline-order", storage, 8, 4);
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(1000)) else {
        panic!("серия не началась");
    };
    let first = rig.offered.load(Ordering::SeqCst); // следующий отданный кадр
    // Номер потока совпадает с номером кадра стенда: ломаем чтение кадра, идущего четвёртым в серии.
    rig.failing_sequences.lock().unwrap().insert(first + 2);
    rig.offer_frames_paced(5);
    rig.wait_for_handled(5);
    rig.advance_gyro_to(timestamp_of(rig.offered.load(Ordering::SeqCst)).as_nanos());
    rig.producer.begin_stream(Arc::clone(&rig.passport));
    let (last, _) = rig.finished_series();

    let events = journal_events(&last);
    let kinds: Vec<&str> = events
        .iter()
        .map(|event| match event {
            FrameEvent::Written(_) => "written",
            FrameEvent::Skipped(skipped) if skipped.reason == SkipReason::BufferReadFailed => "skipped",
            FrameEvent::Skipped(_) => "skipped-other",
            FrameEvent::Interrupted(_) => "interrupted",
        })
        .collect();
    let skip_position = kinds
        .iter()
        .position(|kind| *kind == "skipped")
        .expect("пропуск назван");
    let interruption_position = kinds
        .iter()
        .position(|kind| *kind == "interrupted")
        .expect("прерывание названо");
    assert_eq!(
        interruption_position,
        kinds.len() - 1,
        "прерывание — последнее: {kinds:?}"
    );
    assert!(skip_position > 0 && skip_position < interruption_position, "{kinds:?}");
    // Кадры до пропуска записаны ДО него, кадры после — после: порядок событий = порядок наступления.
    assert!(
        kinds[..skip_position].iter().all(|kind| *kind == "written"),
        "{kinds:?}"
    );
    assert!(
        kinds[skip_position + 1..interruption_position]
            .iter()
            .all(|kind| *kind == "written"),
        "{kinds:?}"
    );
    let sequences: Vec<u64> = events
        .iter()
        .filter_map(|event| match event {
            FrameEvent::Written(written) => Some(written.sequence.0),
            _ => None,
        })
        .collect();
    assert!(
        sequences.windows(2).all(|pair| pair[0] < pair[1]),
        "кадры идут по порядку: {sequences:?}"
    );
    assert_written_frames_equal_camera_bytes(&last);
    rig.assert_no_leaked_leases();
}

#[test]
fn storage_full_midway_is_out_of_space_and_unwritten_frames_are_not_counted_as_written() {
    // Первые 3 записи проходят, дальше «нет места». Кадры, уже подготовленные в ячейках, записанными
    // не числятся и в журнал не попадают: исход серии (OutOfSpace) объясняет, почему кадров меньше.
    let (storage, _) = ScriptedStorage::new(SinkBehavior {
        full_from_write: Some(3),
        write_delay: Duration::from_millis(5),
        ..SinkBehavior::default()
    });
    let rig = rig_with("pipeline-full", storage, 8, 4);
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(1000)) else {
        panic!("серия не началась");
    };
    for _ in 0..8 {
        rig.offer_next_frame();
        rig.poll_viewfinder();
        std::thread::sleep(Duration::from_millis(3));
    }
    let (last, mut reader) = rig.finished_series();
    let summary = closed_summary(&last);
    assert_eq!(summary.outcome, SeriesOutcome::OutOfSpace);
    assert_eq!(
        summary.counters.written, 3,
        "записаны ровно те, что легли на накопитель"
    );
    assert_eq!(reader.written_frames().len(), 3);
    assert_eq!(
        journal_events(&last).len(),
        3,
        "в журнале нет ни одного неизвестного кадра"
    );
    for index in 0..3 {
        let frame = Rig::read_frame(&mut reader, index);
        assert_eq!(
            frame.regions[0].bytes,
            bytes_of_frame(frame_of(frame.passport.sensor_timestamp))
        );
    }
    let report = verify(&last.directory).expect("проверка");
    assert!(
        matches!(
            report.problems.as_slice(),
            [VerifyProblem::OutcomeNotSuccessful {
                outcome: SeriesOutcome::OutOfSpace
            }]
        ),
        "кроме названного исхода нарушений нет: {:?}",
        report.problems
    );
    rig.assert_no_leaked_leases();
}

#[test]
fn no_free_cell_makes_the_camera_queue_overflow_into_named_skips() {
    // Одна ячейка и запертый флеш: кадр 0 пишется (стоит), рекордер ждёт возврата ячейки, а кадры
    // копятся в очереди и при её переполнении становятся названными пропусками.
    const OFFERED: u64 = 12;
    let gate = WriteGate::closed();
    let (storage, _) = ScriptedStorage::new(SinkBehavior {
        gate: Some(Arc::clone(&gate)),
        ..SinkBehavior::default()
    });
    let rig = rig_with("pipeline-no-cell", storage, 3, 1);
    let _open_on_exit = OpenGateOnDrop(Arc::clone(&gate));
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(OFFERED as u32)) else {
        panic!("серия не началась");
    };
    // Первый кадр серии уже отдан флешу (begin его принял). Остальные ждут ячейку.
    while rig.offered.load(Ordering::SeqCst) < OFFERED {
        rig.offer_next_frame();
        rig.poll_viewfinder();
    }
    wait_for(
        "очередь переполнилась и назвала потери",
        || rig.stream.counters().lossless_defects > 0,
    );
    gate.open();
    let (last, _) = rig.finished_series();
    let summary = closed_summary(&last);
    let overflow = summary
        .counters
        .skipped
        .get(&SkipReason::QueueOverflow)
        .copied()
        .unwrap_or(0);
    assert!(overflow > 0, "переполнение названо: {:?}", summary.counters);
    assert_eq!(summary.counters.skipped_total(), overflow, "других потерь нет");
    assert_eq!(
        summary.counters.written + overflow,
        OFFERED,
        "каждый кадр серии либо записан, либо назван пропуском"
    );
    assert_eq!(summary.outcome, SeriesOutcome::CompletedWithSkips);
    assert_written_frames_equal_camera_bytes(&last);
    rig.assert_no_leaked_leases();
}

#[test]
fn flash_that_never_returns_a_cell_ends_the_series_as_write_failed() {
    let gate = WriteGate::closed();
    let (storage, _) = ScriptedStorage::new(SinkBehavior {
        gate: Some(Arc::clone(&gate)),
        ..SinkBehavior::default()
    });
    let rig = Rig::with_options(
        "pipeline-stuck-flash",
        RigOptions {
            queue_depth: 4,
            storage,
            staging_slots: 1,
            staging_wait_timeout_ms: 100,
            ..RigOptions::default()
        },
    );
    let _open_on_exit = OpenGateOnDrop(Arc::clone(&gate));
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(1000)) else {
        panic!("серия не началась");
    };
    // Рекордер ждёт ячейку 100 мс и закрывается, но его закрытие ждёт запертую запись: отпускаем после срока.
    std::thread::sleep(Duration::from_millis(400));
    gate.open();
    let (last, _) = rig.finished_series();
    match &closed_summary(&last).outcome {
        SeriesOutcome::WriteFailed { message } => assert!(message.contains("ячейк"), "{message}"),
        other => panic!("ждали WriteFailed, вышло {other:?}"),
    }
    rig.assert_no_leaked_leases();
}

#[test]
fn panic_in_the_flash_stage_is_write_failed_and_the_recorder_survives() {
    let (storage, _) = ScriptedStorage::new(SinkBehavior {
        panic_on_write: Some(2),
        ..SinkBehavior::default()
    });
    let rig = rig_with("pipeline-panic", storage, 8, 4);
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(1000)) else {
        panic!("серия не началась");
    };
    for _ in 0..6 {
        rig.offer_next_frame();
        rig.poll_viewfinder();
        std::thread::sleep(Duration::from_millis(3));
    }
    let (last, mut reader) = rig.finished_series();
    let summary = closed_summary(&last);
    match &summary.outcome {
        SeriesOutcome::WriteFailed { message } => assert!(message.contains("паника"), "{message}"),
        other => panic!("ждали WriteFailed, вышло {other:?}"),
    }
    assert_eq!(summary.counters.written, 2, "записаны кадры до паники");
    let frame = Rig::read_frame(&mut reader, 1);
    assert_eq!(
        frame.regions[0].bytes,
        bytes_of_frame(frame_of(frame.passport.sensor_timestamp))
    );
    rig.assert_no_leaked_leases();

    // Рекордер жив: следующая серия (запись №2 уже была, паники больше нет) проходит целиком.
    let BeginOutcome::Started(_) = rig.begin_with_first_frame(request(3)) else {
        panic!("рекордер после паники стадии записи не принимает серию");
    };
    rig.feed_until_idle(40);
    let (second, _) = rig.finished_series();
    assert_eq!(closed_summary(&second).outcome, SeriesOutcome::Completed);
    rig.assert_no_leaked_leases();
}
