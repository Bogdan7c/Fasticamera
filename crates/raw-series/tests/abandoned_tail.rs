//! Оборванная серия: убитый посреди записи процесс оставляет обрезанную последнюю строку журнала
//! или гироскопа. Серия без итога открывается, строка отбрасывается с предупреждением;
//! у серии с итогом обрезка остаётся ошибкой.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs;
use std::path::Path;

use common::*;
use raw_series::verify::{VerifyProblem, VerifyWarning};
use raw_series::{
    CameraLostFrames, ClosingFacts, FrameIndex, ReaderWarning, SeriesCompletion, SeriesReadError, SeriesReader,
    SeriesTermination, SeriesWriter, verify,
};

/// Три кадра и гироскоп, писатель брошен без `finish` (убитое приложение).
fn write_abandoned(dir: &Path) {
    let mut writer = SeriesWriter::create(dir, default_start("tail")).expect("создать");
    for sequence in 0..3u64 {
        writer
            .write_frame(header_for(sequence), &buffer_for(sequence))
            .expect("кадр");
    }
    writer
        .append_gyro(&gyro_stream(FIRST_TIMESTAMP_NANOS, FIRST_TIMESTAMP_NANOS + 50_000_000))
        .expect("гиро");
}

/// Отрезает `cut_bytes` с конца файла серии.
fn chop_tail(dir: &Path, name: &str, cut_bytes: usize) {
    let path = dir.join(name);
    let bytes = fs::read(&path).expect("файл");
    fs::write(&path, &bytes[..bytes.len() - cut_bytes]).expect("обрезать");
}

#[test]
fn abandoned_series_with_a_cut_last_log_line_opens_without_that_frame_and_warns() {
    let dir = TestDir::new("tail-log");
    write_abandoned(&dir.series_dir());
    // Последняя строка журнала (кадр 2) оборвана посередине вместе с её `\n`.
    chop_tail(&dir.series_dir(), "frames.jsonl", 40);

    let mut reader = SeriesReader::open(&dir.series_dir()).expect("оборванная серия открывается");
    assert_eq!(reader.completion(), SeriesCompletion::AbandonedWithoutOutcome);
    assert_eq!(reader.written_frames().len(), 2, "кадр с обрезанной строкой не записан");
    assert!(matches!(
        reader.read_frame(FrameIndex(2)),
        Err(SeriesReadError::FrameOutOfRange { written: 2, .. })
    ));
    assert!(reader.read_frame(FrameIndex(1)).is_ok());
    assert!(
        matches!(
            reader.warnings(),
            [ReaderWarning::UnfinishedLastLineDropped { file: "frames.jsonl", line: 3, bytes }] if *bytes > 0
        ),
        "{:?}",
        reader.warnings()
    );
}

#[test]
fn verify_reports_the_dropped_line_and_the_orphan_frame_bytes_as_warnings() {
    let dir = TestDir::new("tail-verify");
    write_abandoned(&dir.series_dir());
    chop_tail(&dir.series_dir(), "frames.jsonl", 40);

    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(report.frames_written, 2);
    assert!(report.problems.contains(&VerifyProblem::AbandonedWithoutOutcome));
    assert!(
        report.warnings.iter().any(|warning| matches!(
            warning,
            VerifyWarning::UnfinishedLastLineDropped {
                file: "frames.jsonl",
                line: 3,
                ..
            }
        )),
        "{:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| matches!(warning, VerifyWarning::TrailingBytesInFrames { .. })),
        "байты кадра без строки журнала видны: {:?}",
        report.warnings
    );
}

#[test]
fn abandoned_series_with_a_cut_last_gyro_line_drops_only_that_sample() {
    let dir = TestDir::new("tail-gyro");
    write_abandoned(&dir.series_dir());
    let full = {
        let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
        let slice = reader
            .gyro_between(
                shell_contract::clock::BoottimeNanos::from_nanos(0),
                shell_contract::clock::BoottimeNanos::from_nanos(i64::MAX),
                raw_series::GyroPolicy::default(),
            )
            .expect("гиро");
        slice.samples.len()
    };
    chop_tail(&dir.series_dir(), "gyro.jsonl", 10);

    let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    assert!(reader.warnings().is_empty(), "гироскоп читается лениво");
    let slice = reader
        .gyro_between(
            shell_contract::clock::BoottimeNanos::from_nanos(0),
            shell_contract::clock::BoottimeNanos::from_nanos(i64::MAX),
            raw_series::GyroPolicy::default(),
        )
        .expect("оборванная строка гироскопа не ошибка");
    assert_eq!(slice.samples.len(), full - 1);
    assert!(matches!(
        reader.warnings(),
        [ReaderWarning::UnfinishedLastLineDropped { file: "gyro.jsonl", .. }]
    ));
}

#[test]
fn finished_series_with_a_cut_log_or_gyro_line_stays_an_error_with_the_place() {
    let dir = TestDir::new("tail-finished");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("tail")).expect("создать");
    for sequence in 0..3u64 {
        writer
            .write_frame(header_for(sequence), &buffer_for(sequence))
            .expect("кадр");
    }
    writer
        .append_gyro(&gyro_stream(FIRST_TIMESTAMP_NANOS, FIRST_TIMESTAMP_NANOS + 50_000_000))
        .expect("гиро");
    writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: facts(),
            reader_pool_exhaustions: 0,
            camera_lost_frames: CameraLostFrames::Counted(0),
        })
        .expect("закрыть");

    chop_tail(&dir.series_dir(), "gyro.jsonl", 10);
    let mut reader = SeriesReader::open(&dir.series_dir()).expect("журнал кадров цел");
    let error = reader
        .gyro_between(
            shell_contract::clock::BoottimeNanos::from_nanos(0),
            shell_contract::clock::BoottimeNanos::from_nanos(i64::MAX),
            raw_series::GyroPolicy::default(),
        )
        .expect_err("у закрытой серии обрезка — ошибка");
    match error {
        SeriesReadError::Malformed { place, .. } => assert!(place.to_string().starts_with("gyro.jsonl, строка")),
        other => panic!("ждали Malformed, получено {other:?}"),
    }

    chop_tail(&dir.series_dir(), "frames.jsonl", 40);
    assert!(matches!(
        SeriesReader::open(&dir.series_dir()).expect_err("журнал обрезан"),
        SeriesReadError::Malformed { .. }
    ));
}
