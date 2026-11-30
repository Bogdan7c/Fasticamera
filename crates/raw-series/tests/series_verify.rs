//! Проверка серии `verify`: годность, названные и неназванные потери, дыры, гироскоп.

// В тестах падение (`expect`) и есть способ сообщить о провале, в том числе во вспомогательных функциях.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::FrameSequence;
use common::*;
use raw_series::verify::{CompletionReport, VerifyProblem, VerifyWarning};
use raw_series::{
    CameraLostFrames, ClosingFacts, FrameHeader, FrameIndex, GyroCoverage, Interruption, InterruptionCause,
    SeriesOutcome, SeriesReadError, SeriesTermination, SeriesWriter, SkipReason, SkippedFrame, verify,
};

/// Кадр с заданным номером потока и временем (мс от начала).
fn header_at(sequence: u64, time_ms: i64) -> FrameHeader {
    FrameHeader {
        sequence: FrameSequence(sequence),
        sensor_timestamp: SensorTimestamp::from_nanos(FIRST_TIMESTAMP_NANOS + time_ms * 1_000_000),
        capture: header_for(sequence).capture,
    }
}

fn finish(writer: SeriesWriter, termination: SeriesTermination) {
    finish_with_stream_losses(writer, termination, StreamLosses::default());
}

/// Счётчики потока за серию, которые закрывающий передаёт писателю.
#[derive(Default, Clone, Copy)]
struct StreamLosses {
    reader_pool_exhaustions: u64,
    camera_lost_frames: u64,
}

fn finish_with_stream_losses(writer: SeriesWriter, termination: SeriesTermination, losses: StreamLosses) {
    writer
        .finish(ClosingFacts {
            termination,
            end_facts: facts(),
            reader_pool_exhaustions: losses.reader_pool_exhaustions,
            camera_lost_frames: CameraLostFrames::Counted(losses.camera_lost_frames),
        })
        .expect("закрыть серию");
}

/// Серия из кадров `(sequence, время мс)` с гироскопом на 0..=500 мс.
fn write_series(directory: &Path, frames: &[(u64, i64)], termination: SeriesTermination) {
    let mut writer = SeriesWriter::create(directory, default_start("verify")).expect("создать");
    for &(sequence, time_ms) in frames {
        writer
            .write_frame(header_at(sequence, time_ms), &buffer_for(sequence))
            .expect("кадр");
    }
    writer
        .append_gyro(&gyro_stream(
            FIRST_TIMESTAMP_NANOS - 20_000_000,
            FIRST_TIMESTAMP_NANOS + 500_000_000,
        ))
        .expect("гиро");
    finish(writer, termination);
}

const STEADY: [(u64, i64); 4] = [(0, 0), (1, 17), (2, 33), (3, 50)];

#[test]
fn a_clean_series_is_usable_with_continuous_timestamps_and_full_gyro() {
    let dir = TestDir::new("v-clean");
    write_series(&dir.series_dir(), &STEADY, SeriesTermination::ReachedRequestedLength);
    let report = verify(&dir.series_dir()).expect("читается");
    assert!(report.is_usable(), "проблемы: {:?}", report.problems);
    assert_eq!(report.frames_written, 4);
    assert_eq!(
        report.completion,
        CompletionReport::Finished {
            outcome: SeriesOutcome::Completed
        }
    );
    assert!(report.timestamps.gaps.is_empty());
    assert_eq!(report.timestamps.median_interval_nanos, Some(17_000_000));
    assert_eq!(report.gyro.expect("интервал гироскопа").coverage, GyroCoverage::Full);
    assert!(report.warnings.is_empty());
    assert_eq!(report.sequence_losses.unnamed_total, 0);
}

/// Серия с гироскопом из ровных кадров `STEADY`, закрытая с заданными счётчиками потока.
fn write_steady_series_with_losses(directory: &Path, losses: StreamLosses) {
    let mut writer = SeriesWriter::create(directory, default_start("verify")).expect("создать");
    for &(sequence, time_ms) in &STEADY {
        writer
            .write_frame(header_at(sequence, time_ms), &buffer_for(sequence))
            .expect("кадр");
    }
    writer
        .append_gyro(&gyro_stream(
            FIRST_TIMESTAMP_NANOS - 20_000_000,
            FIRST_TIMESTAMP_NANOS + 500_000_000,
        ))
        .expect("гиро");
    finish_with_stream_losses(writer, SeriesTermination::ReachedRequestedLength, losses);
}

#[test]
fn pool_exhaustions_and_camera_losses_are_separate_warnings_not_unusable() {
    let dir = TestDir::new("v-camera-drops");
    let losses = StreamLosses {
        reader_pool_exhaustions: 1,
        camera_lost_frames: 3,
    };
    write_steady_series_with_losses(&dir.series_dir(), losses);
    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(report.reader_pool_exhaustions, 1);
    assert_eq!(report.camera_lost_frames, CameraLostFrames::Counted(3));
    assert!(
        report
            .warnings
            .contains(&VerifyWarning::ReaderPoolExhausted { count: 1 })
    );
    assert!(report.warnings.contains(&VerifyWarning::CameraLostFrames { frames: 3 }));
    assert!(
        report.is_usable(),
        "исчерпание пула и потеря камеры годность не отнимают: {:?}",
        report.problems
    );
}

/// Новая серия без потерь: «посчитано, 0» — не «не считалось», и предупреждений нет.
#[test]
fn a_new_series_without_losses_reports_counted_zero_and_no_loss_warnings() {
    let dir = TestDir::new("v-no-losses");
    write_steady_series_with_losses(&dir.series_dir(), StreamLosses::default());
    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(report.reader_pool_exhaustions, 0);
    assert_eq!(report.camera_lost_frames, CameraLostFrames::Counted(0));
    assert!(report.warnings.is_empty(), "предупреждения: {:?}", report.warnings);
}

#[test]
fn a_corrupted_frame_makes_the_series_unusable_and_names_the_frame() {
    let dir = TestDir::new("v-crc");
    write_series(&dir.series_dir(), &STEADY, SeriesTermination::ReachedRequestedLength);
    let frames_path = dir.series_dir().join("frames.bin");
    let mut bytes = fs::read(&frames_path).expect("frames.bin");
    bytes[232 * 2 + 5] ^= 0x01;
    fs::write(&frames_path, bytes).expect("записать");
    let report = verify(&dir.series_dir()).expect("читается");
    assert!(!report.is_usable());
    assert_eq!(
        report.problems,
        vec![VerifyProblem::CrcMismatch { frame: FrameIndex(2) }]
    );
}

#[test]
fn an_abandoned_series_is_reported_not_usable() {
    let dir = TestDir::new("v-abandoned");
    {
        let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("verify")).expect("создать");
        writer.write_frame(header_at(0, 0), &buffer_for(0)).expect("кадр");
    }
    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(report.completion, CompletionReport::AbandonedWithoutOutcome);
    assert!(report.problems.contains(&VerifyProblem::AbandonedWithoutOutcome));
    assert!(!report.is_usable());
}

#[test]
fn a_hole_in_frame_numbers_without_a_skip_event_is_an_unnamed_loss() {
    let dir = TestDir::new("v-unnamed");
    // Кадры 1 и 2 потока пропали, и о них нигде не сказано.
    write_series(
        &dir.series_dir(),
        &[(0, 0), (3, 50)],
        SeriesTermination::ReachedRequestedLength,
    );
    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(report.sequence_losses.unnamed_total, 2);
    assert_eq!(report.sequence_losses.unnamed_listed, vec![1, 2]);
    assert_eq!(report.problems, vec![VerifyProblem::UnnamedFrameLoss { count: 2 }]);
}

#[test]
fn named_skips_cover_the_hole_and_the_series_stays_usable() {
    let dir = TestDir::new("v-named");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("verify")).expect("создать");
    writer.write_frame(header_at(0, 0), &buffer_for(0)).expect("кадр 0");
    for lost in 1..=2u64 {
        writer
            .record_skip(SkippedFrame {
                sequence: Some(FrameSequence(lost)),
                sensor_timestamp: None,
                reason: SkipReason::QueueOverflow,
            })
            .expect("пропуск");
    }
    writer.write_frame(header_at(3, 50), &buffer_for(3)).expect("кадр 3");
    writer
        .append_gyro(&gyro_stream(
            FIRST_TIMESTAMP_NANOS - 20_000_000,
            FIRST_TIMESTAMP_NANOS + 100_000_000,
        ))
        .expect("гиро");
    finish(writer, SeriesTermination::ReachedRequestedLength);

    let report = verify(&dir.series_dir()).expect("читается");
    assert!(report.is_usable(), "проблемы: {:?}", report.problems);
    assert_eq!(report.sequence_losses.named, 2);
    assert_eq!(report.skipped.get(&SkipReason::QueueOverflow), Some(&2));
    assert_eq!(
        report.completion,
        CompletionReport::Finished {
            outcome: SeriesOutcome::CompletedWithSkips
        }
    );
}

#[test]
fn frames_discarded_by_an_interruption_do_not_cover_a_hole_between_written_frames() {
    let dir = TestDir::new("v-discard-not-hole");
    // Кадры 2..=4 потеряны МЕЖДУ записанными 1 и 5 и нигде не названы; прерывание выбросило ещё 3 в хвосте.
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("verify")).expect("создать");
    for (sequence, time_ms) in [(0u64, 0i64), (1, 17), (5, 83), (6, 100)] {
        writer
            .write_frame(header_at(sequence, time_ms), &buffer_for(sequence))
            .expect("кадр");
    }
    writer
        .record_interruption(Interruption {
            cause: InterruptionCause::StreamRestarted,
            discarded: 3,
        })
        .expect("прерывание");
    writer
        .append_gyro(&gyro_stream(
            FIRST_TIMESTAMP_NANOS - 20_000_000,
            FIRST_TIMESTAMP_NANOS + 500_000_000,
        ))
        .expect("гиро");
    finish(
        writer,
        SeriesTermination::CameraInterrupted {
            cause: InterruptionCause::StreamRestarted,
        },
    );

    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(report.sequence_losses.unnamed_total, 3);
    assert_eq!(report.sequence_losses.unnamed_listed, vec![2, 3, 4]);
    assert_eq!(report.sequence_losses.discarded_at_interruptions, 3);
    assert!(report.problems.contains(&VerifyProblem::UnnamedFrameLoss { count: 3 }));
    assert!(!report.is_usable());
}

#[test]
fn a_long_pause_between_frames_is_a_timestamp_gap_warning_with_its_place() {
    let dir = TestDir::new("v-gap");
    // Шаг 17 мс, затем пауза 100 мс (больше 1,5 медианы) между кадрами 2 и 3.
    write_series(
        &dir.series_dir(),
        &[(0, 0), (1, 17), (2, 34), (3, 134), (4, 151)],
        SeriesTermination::ReachedRequestedLength,
    );
    // Номера идут подряд, значит пауза во времени без потери номеров — предупреждение, не проблема.
    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(report.timestamps.gaps.len(), 1);
    assert_eq!(report.timestamps.gaps[0].after_frame, FrameIndex(2));
    assert_eq!(report.timestamps.gaps[0].interval_nanos, 100_000_000);
    assert!(report.warnings.contains(&VerifyWarning::TimestampGaps { count: 1 }));
    assert!(report.is_usable());
}

#[test]
fn missing_gyro_is_a_warning_with_no_data_coverage() {
    let dir = TestDir::new("v-nogyro");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("verify")).expect("создать");
    writer.write_frame(header_at(0, 0), &buffer_for(0)).expect("кадр");
    writer.write_frame(header_at(1, 17), &buffer_for(1)).expect("кадр");
    finish(writer, SeriesTermination::ReachedRequestedLength);
    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(report.gyro.expect("интервал").coverage, GyroCoverage::NoData);
    assert!(report.warnings.contains(&VerifyWarning::GyroNotCovering));
    assert!(report.is_usable());
}

#[test]
fn out_of_space_outcome_is_not_a_usable_series() {
    let dir = TestDir::new("v-outcome");
    write_series(&dir.series_dir(), &STEADY, SeriesTermination::OutOfSpace);
    let report = verify(&dir.series_dir()).expect("читается");
    assert_eq!(
        report.problems,
        vec![VerifyProblem::OutcomeNotSuccessful {
            outcome: SeriesOutcome::OutOfSpace
        }]
    );
}

#[test]
fn bytes_after_the_last_frame_are_reported_as_a_warning() {
    let dir = TestDir::new("v-tail");
    write_series(&dir.series_dir(), &STEADY, SeriesTermination::ReachedRequestedLength);
    let mut frames = OpenOptions::new()
        .append(true)
        .open(dir.series_dir().join("frames.bin"))
        .expect("открыть");
    frames.write_all(&[0u8; 77]).expect("дописать хвост");
    let report = verify(&dir.series_dir()).expect("читается");
    assert!(
        report
            .warnings
            .contains(&VerifyWarning::TrailingBytesInFrames { bytes: 77 })
    );
}

#[test]
fn manifest_counters_that_disagree_with_the_log_are_a_problem() {
    let dir = TestDir::new("v-counters");
    write_series(&dir.series_dir(), &STEADY, SeriesTermination::ReachedRequestedLength);
    let manifest_path = dir.series_dir().join("series.json");
    let text = fs::read_to_string(&manifest_path).expect("манифест");
    assert!(text.contains("\"written\": 4"));
    fs::write(&manifest_path, text.replace("\"written\": 4", "\"written\": 5")).expect("записать");
    let report = verify(&dir.series_dir()).expect("читается");
    assert!(
        report
            .problems
            .iter()
            .any(|problem| matches!(problem, VerifyProblem::CountersDisagree { .. }))
    );
}

#[test]
fn an_unreadable_series_is_an_error_not_a_report() {
    let dir = TestDir::new("v-missing");
    assert!(matches!(
        verify(&dir.path().join("no-such-series")).expect_err("каталога нет"),
        SeriesReadError::Manifest(_)
    ));
}
