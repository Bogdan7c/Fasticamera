//! Круг «запись → чтение»: то, что записано, читается теми же байтами и тем же паспортом.

// В тестах падение (`expect`) и есть способ сообщить о провале, в том числе во вспомогательных функциях.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs::{self, OpenOptions};
use std::io::{self, Write};

use camera_contract::frame_passport::{FrameSequence, RawFramePassport};
use common::*;
use raw_series::{
    CameraLostFrames, ClosingFacts, DurableWrite, FrameIndex, Interruption, InterruptionCause, RegionKind,
    RegionRequest, SeriesCompletion, SeriesOutcome, SeriesReadError, SeriesReader, SeriesTermination, SeriesWriteError,
    SeriesWriter, SkipReason, SkippedFrame,
};

fn closing(termination: SeriesTermination) -> ClosingFacts {
    ClosingFacts {
        termination,
        end_facts: facts(),
        reader_pool_exhaustions: 0,
        camera_lost_frames: CameraLostFrames::Counted(0),
    }
}

fn write_three_frames(directory: &std::path::Path, stream_lens: bool) -> raw_series::SeriesSummary {
    let lens = if stream_lens {
        calibrated_lens_shading()
    } else {
        not_calibrated()
    };
    let start = start_with(
        stream_passport(lens),
        vec![
            RegionRequest::whole_buffer("full"),
            RegionRequest::crop("center", crop_rect()),
        ],
        "roundtrip",
    );
    let mut writer = SeriesWriter::create(directory, start).expect("создать серию");
    for sequence in 0..3u64 {
        let index = writer
            .write_frame(header_for(sequence), &buffer_for(sequence))
            .expect("кадр");
        assert_eq!(index, FrameIndex(sequence));
    }
    writer
        .finish(closing(SeriesTermination::ReachedRequestedLength))
        .expect("закрыть серию")
}

#[test]
fn frames_read_back_with_identical_bytes_passport_and_regions() {
    let dir = TestDir::new("roundtrip");
    let summary = write_three_frames(&dir.series_dir(), false);
    assert_eq!(summary.outcome, SeriesOutcome::Completed);
    assert_eq!(summary.counters.written, 3);

    let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    assert_eq!(
        reader.completion(),
        SeriesCompletion::Finished(SeriesOutcome::Completed)
    );
    let stream = stream_passport(not_calibrated());
    for sequence in 0..3u64 {
        let frame = reader.read_frame(FrameIndex(sequence)).expect("кадр");
        // Паспорт кадра «как видел бы ISP»: поток из манифеста + запись кадра, включая Missing-мету.
        let header = header_for(sequence);
        assert_eq!(
            frame.passport,
            RawFramePassport {
                stream: stream.clone(),
                sequence: header.sequence,
                sensor_timestamp: header.sensor_timestamp,
                capture: header.capture,
            }
        );
        // «Весь кадр» — все байты буфера как есть, со stride и хвостами строк.
        let original = buffer_for(sequence);
        let full = frame.region("full").expect("область full");
        assert_eq!(full.kind, RegionKind::WholeBuffer);
        assert_eq!(full.bytes, original);
        assert_eq!(full.row_stride_bytes, STRIDE);
        assert_eq!(full.rows, HEIGHT);
        // Вырезка — ровно нужные байты, плотно, с прямоугольником.
        let crop = frame.region("center").expect("область center");
        assert_eq!(crop.kind, RegionKind::Crop);
        assert_eq!(crop.rect, crop_rect());
        assert_eq!(crop.row_stride_bytes, 10);
        assert_eq!(crop.rows, 4);
        assert_eq!(crop.bytes, expected_crop_bytes(&original));
    }
}

#[test]
fn whole_region_is_accepted_by_the_isp_receiver_layout_without_recalculation() {
    // Приёмник HostRawFrame::new(width, height, row_stride_bytes, bytes) требует: ширина кратна 4,
    // stride ≥ ширина/4·5 и bytes.len() == height·stride. Читатель обязан отдавать именно это.
    let dir = TestDir::new("isp-layout");
    write_three_frames(&dir.series_dir(), false);
    let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    let frame = reader.read_frame(FrameIndex(0)).expect("кадр");
    let full = frame.region("full").expect("full");
    let width = full.rect.size.width;
    assert_eq!(width % 4, 0);
    assert!(u64::from(full.row_stride_bytes) >= u64::from(width / 4) * 5);
    assert_eq!(
        full.bytes.len() as u64,
        u64::from(full.rows) * u64::from(full.row_stride_bytes)
    );
    assert_eq!((full.rect.size.width, full.rect.size.height), (WIDTH, HEIGHT));
}

#[test]
fn calibrated_lens_shading_grid_survives_the_manifest_exactly() {
    let dir = TestDir::new("lens");
    write_three_frames(&dir.series_dir(), true);
    let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    let frame = reader.read_frame(FrameIndex(0)).expect("кадр");
    let expected = stream_passport(calibrated_lens_shading());
    // Равенство по значению включает точки сетки: сводка без точек его бы не прошла.
    assert_eq!(*frame.passport.stream, *expected);
    let calibration = frame.passport.stream.lens_shading.calibration().expect("калибровка");
    assert_eq!(calibration.grid.points()[1][0], 1.234_567_9_f32);
}

#[test]
fn skips_and_interruptions_are_logged_and_counted_by_reason() {
    let dir = TestDir::new("skips");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("skips")).expect("создать");
    writer.write_frame(header_for(0), &buffer_for(0)).expect("кадр 0");
    writer
        .record_skip(SkippedFrame {
            sequence: Some(FrameSequence(1)),
            sensor_timestamp: Some(timestamp_of(1)),
            reason: SkipReason::QueueOverflow,
        })
        .expect("пропуск");
    writer
        .record_skip(SkippedFrame {
            sequence: None,
            sensor_timestamp: None,
            reason: SkipReason::BufferReadFailed,
        })
        .expect("пропуск без номера");
    writer.write_frame(header_for(2), &buffer_for(2)).expect("кадр 2");
    writer
        .record_interruption(Interruption {
            cause: InterruptionCause::CameraSwitched,
            discarded: 2,
        })
        .expect("прерывание");
    let summary = writer
        .finish(closing(SeriesTermination::CameraInterrupted {
            cause: InterruptionCause::CameraSwitched,
        }))
        .expect("закрыть");
    assert_eq!(
        summary.outcome,
        SeriesOutcome::CameraInterrupted {
            cause: InterruptionCause::CameraSwitched
        }
    );
    assert_eq!(summary.counters.written, 2);
    assert_eq!(summary.counters.skipped.get(&SkipReason::QueueOverflow), Some(&1));
    assert_eq!(summary.counters.skipped.get(&SkipReason::BufferReadFailed), Some(&1));
    assert_eq!(summary.counters.interruptions, 1);

    let reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    assert_eq!(reader.written_frames().len(), 2);
    assert_eq!(reader.skipped_frames().len(), 2);
    assert_eq!(reader.interruptions()[0].discarded, 2);
    assert_eq!(reader.manifest().counters, summary.counters);
}

#[test]
fn reaching_the_length_with_skips_is_completed_with_skips() {
    let dir = TestDir::new("with-skips");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("with-skips")).expect("создать");
    writer.write_frame(header_for(0), &buffer_for(0)).expect("кадр");
    writer
        .record_skip(SkippedFrame {
            sequence: Some(FrameSequence(1)),
            sensor_timestamp: None,
            reason: SkipReason::QueueOverflow,
        })
        .expect("пропуск");
    let summary = writer
        .finish(closing(SeriesTermination::ReachedRequestedLength))
        .expect("закрыть");
    assert_eq!(summary.outcome, SeriesOutcome::CompletedWithSkips);
}

#[test]
fn series_without_outcome_reads_as_abandoned_and_keeps_its_frames() {
    let dir = TestDir::new("abandoned");
    {
        let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("abandoned")).expect("создать");
        writer.write_frame(header_for(0), &buffer_for(0)).expect("кадр");
        // Писатель уничтожен без finish: так выглядит убитое приложение.
    }
    let mut reader = SeriesReader::open(&dir.series_dir()).expect("оборванная серия читается");
    assert_eq!(reader.completion(), SeriesCompletion::AbandonedWithoutOutcome);
    let frame = reader.read_frame(FrameIndex(0)).expect("записанный кадр цел");
    assert_eq!(frame.region("full").expect("full").bytes, buffer_for(0));
}

#[test]
fn wrong_buffer_length_is_an_error_and_leaves_the_writer_usable() {
    let dir = TestDir::new("length");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("length")).expect("создать");
    let mut short = buffer_for(0);
    short.pop();
    let error = writer.write_frame(header_for(0), &short).expect_err("короткий буфер");
    assert!(matches!(
        error,
        SeriesWriteError::BufferLengthMismatch {
            expected_bytes: 192,
            actual_bytes: 191
        }
    ));
    assert_eq!(writer.frames_written(), 0);
    // Отказ до записи байт: писатель не отравлен и принимает нормальный кадр с индексом 0.
    assert_eq!(
        writer
            .write_frame(header_for(0), &buffer_for(0))
            .expect("нормальный кадр"),
        FrameIndex(0)
    );
}

#[test]
fn creating_over_an_existing_series_is_refused() {
    let dir = TestDir::new("exists");
    write_three_frames(&dir.series_dir(), false);
    let error = SeriesWriter::create(&dir.series_dir(), default_start("again")).expect_err("серия уже есть");
    assert!(matches!(error, SeriesWriteError::AlreadyExists { .. }));
}

#[test]
fn layout_that_disagrees_with_the_stream_is_refused() {
    let dir = TestDir::new("disagree");
    let mut start = default_start("disagree");
    start.buffer.width = 8;
    start.buffer.row_stride_bytes = 12;
    start.buffer.buffer_bytes = 12 * u64::from(HEIGHT);
    let error = SeriesWriter::create(&dir.series_dir(), start).expect_err("не совпадает с потоком");
    assert!(matches!(error, SeriesWriteError::Layout(_)));
    // Ничего не создано: отказ до первой записи на диск.
    assert!(!dir.series_dir().exists());
}

#[test]
fn manifest_has_no_leftover_temp_file_after_finish() {
    let dir = TestDir::new("atomic");
    write_three_frames(&dir.series_dir(), false);
    assert!(dir.series_dir().join("series.json").exists());
    assert!(!dir.series_dir().join("series.json.tmp").exists());
}

// ---- Повреждения -------------------------------------------------------------------------------------------

#[test]
fn truncated_frames_bin_gives_an_error_with_the_place() {
    let dir = TestDir::new("trunc-bin");
    write_three_frames(&dir.series_dir(), false);
    let frames_path = dir.series_dir().join("frames.bin");
    let frame_bytes = 192 + 40; // весь буфер 24×8 + вырезка 10×4
    let file = OpenOptions::new().write(true).open(&frames_path).expect("открыть");
    file.set_len(frame_bytes + frame_bytes / 2)
        .expect("обрезать посередине второго кадра");

    let mut reader = SeriesReader::open(&dir.series_dir()).expect("журнал цел");
    assert!(reader.read_frame(FrameIndex(0)).is_ok());
    match reader.read_frame(FrameIndex(1)).expect_err("второй кадр обрезан") {
        SeriesReadError::FramesTruncated { frame, place, .. } => {
            assert_eq!(frame, FrameIndex(1));
            assert_eq!(place.to_string(), format!("frames.bin, смещение {frame_bytes}"));
        }
        other => panic!("ожидалась FramesTruncated, получено {other:?}"),
    }
    assert!(matches!(
        reader.read_frame(FrameIndex(2)).expect_err("третий кадр отсутствует"),
        SeriesReadError::FramesTruncated { .. }
    ));
}

#[test]
fn truncated_frame_log_gives_an_error_naming_the_line() {
    let dir = TestDir::new("trunc-log");
    write_three_frames(&dir.series_dir(), false);
    let log_path = dir.series_dir().join("frames.jsonl");
    let text = fs::read_to_string(&log_path).expect("журнал");
    let second_line_end = text.match_indices('\n').nth(1).expect("две строки").0;
    // Журнал обрывается посередине третьей строки.
    let cut = second_line_end + 1 + 30;
    fs::write(&log_path, &text.as_bytes()[..cut]).expect("обрезать");

    match SeriesReader::open(&dir.series_dir()).expect_err("журнал обрезан") {
        SeriesReadError::Malformed { place, message } => {
            assert_eq!(place.to_string(), "frames.jsonl, строка 3");
            assert!(message.contains("обрезана"), "сообщение: {message}");
        }
        other => panic!("ожидалась Malformed, получено {other:?}"),
    }
}

#[test]
fn a_flipped_byte_is_a_crc_error_naming_the_frame() {
    let dir = TestDir::new("crc");
    write_three_frames(&dir.series_dir(), false);
    let frames_path = dir.series_dir().join("frames.bin");
    let mut bytes = fs::read(&frames_path).expect("frames.bin");
    let frame_bytes = 232;
    bytes[frame_bytes + 17] ^= 0x40; // внутри кадра 1
    fs::write(&frames_path, bytes).expect("записать");

    let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    assert!(reader.read_frame(FrameIndex(0)).is_ok());
    assert!(matches!(
        reader.read_frame(FrameIndex(1)).expect_err("кадр испорчен"),
        SeriesReadError::CrcMismatch {
            frame: FrameIndex(1),
            ..
        }
    ));
    assert!(reader.read_frame(FrameIndex(2)).is_ok());
}

#[test]
fn unknown_format_version_is_refused_not_guessed() {
    let dir = TestDir::new("version");
    write_three_frames(&dir.series_dir(), false);
    let manifest_path = dir.series_dir().join("series.json");
    let text = fs::read_to_string(&manifest_path).expect("манифест");
    fs::write(&manifest_path, text.replace("\"version\": 1", "\"version\": 2")).expect("записать");
    assert!(matches!(
        SeriesReader::open(&dir.series_dir()).expect_err("версия 2"),
        SeriesReadError::Manifest(_)
    ));
}

#[test]
fn reading_a_frame_past_the_end_is_out_of_range() {
    let dir = TestDir::new("range");
    write_three_frames(&dir.series_dir(), false);
    let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    assert!(matches!(
        reader.read_frame(FrameIndex(3)).expect_err("нет кадра 3"),
        SeriesReadError::FrameOutOfRange { written: 3, .. }
    ));
}

// ---- Нехватка места ----------------------------------------------------------------------------------------

/// Накопитель, который принимает не больше `remaining` байт, затем отвечает «нет места».
struct LimitedStorage {
    file: fs::File,
    remaining: usize,
}

impl Write for LimitedStorage {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        let accepted = bytes.len().min(self.remaining);
        self.remaining -= accepted;
        self.file.write(&bytes[..accepted])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl DurableWrite for LimitedStorage {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }
}

#[test]
fn full_storage_is_out_of_space_and_earlier_frames_stay_readable() {
    let dir = TestDir::new("enospc");
    // Места хватает на полтора кадра: первый записывается целиком, второй обрывается.
    let mut writer = SeriesWriter::create_with_frames_sink(&dir.series_dir(), default_start("enospc"), |path| {
        Ok(LimitedStorage {
            file: fs::File::create_new(path)?,
            remaining: 232 + 100,
        })
    })
    .expect("создать");
    writer
        .write_frame(header_for(0), &buffer_for(0))
        .expect("первый кадр помещается");
    let error = writer
        .write_frame(header_for(1), &buffer_for(1))
        .expect_err("второй не помещается");
    assert!(
        matches!(error, SeriesWriteError::OutOfSpace { .. }),
        "получено {error:?}"
    );
    assert!(error.is_out_of_space());
    // Отравленный писатель больше не принимает кадры, чтобы не склеить мусор.
    assert!(matches!(
        writer.write_frame(header_for(2), &buffer_for(2)).expect_err("отравлен"),
        SeriesWriteError::Poisoned
    ));
    let summary = writer
        .finish(closing(SeriesTermination::OutOfSpace))
        .expect("итог всё же записан");
    assert_eq!(summary.outcome, SeriesOutcome::OutOfSpace);
    assert_eq!(summary.counters.written, 1);

    let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    assert_eq!(
        reader.completion(),
        SeriesCompletion::Finished(SeriesOutcome::OutOfSpace)
    );
    assert_eq!(reader.written_frames().len(), 1);
    let frame = reader
        .read_frame(FrameIndex(0))
        .expect("записанное до нехватки читается");
    assert_eq!(frame.region("full").expect("full").bytes, buffer_for(0));
}

// ---- Гироскоп ----------------------------------------------------------------------------------------------

#[test]
fn gyro_samples_roundtrip_and_coverage_is_full_then_a_gap_is_located() {
    use raw_series::{GyroCoverage, GyroPolicy};
    use shell_contract::clock::BoottimeNanos;

    let dir = TestDir::new("gyro");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("gyro")).expect("создать");
    // 400 Гц на 100 мс, затем пауза 50 мс (гироскоп «замолчал»), затем ещё 100 мс.
    let before_hole = gyro_stream(5_000_000_000, 5_100_000_000);
    let after_hole = gyro_stream(5_150_000_000, 5_250_000_000);
    writer.append_gyro(&before_hole).expect("гиро 1");
    writer.append_gyro(&after_hole).expect("гиро 2");
    let summary = writer.finish(closing(SeriesTermination::Cancelled)).expect("закрыть");
    assert_eq!(summary.gyro.samples, (before_hole.len() + after_hole.len()) as u64);
    assert_eq!(summary.gyro.largest_gap_nanos, Some(50_000_000));

    let mut reader = SeriesReader::open(&dir.series_dir()).expect("открыть");
    let policy = GyroPolicy::default();
    let covered = reader
        .gyro_between(
            BoottimeNanos::from_nanos(5_010_000_000),
            BoottimeNanos::from_nanos(5_090_000_000),
            policy,
        )
        .expect("гиро");
    assert_eq!(covered.coverage, GyroCoverage::Full);
    assert!(
        covered
            .samples
            .iter()
            .all(|sample| sample.time.as_nanos() >= 5_010_000_000)
    );
    // Показания равны записанным побитно (float_roundtrip).
    assert!(covered.samples.iter().all(|sample| before_hole.contains(sample)));

    let with_hole = reader
        .gyro_between(
            BoottimeNanos::from_nanos(5_050_000_000),
            BoottimeNanos::from_nanos(5_200_000_000),
            policy,
        )
        .expect("гиро");
    assert_eq!(
        with_hole.coverage,
        GyroCoverage::Gap {
            missing_from: BoottimeNanos::from_nanos(5_100_000_000),
            missing_to: BoottimeNanos::from_nanos(5_150_000_000)
        }
    );
    let nothing = reader
        .gyro_between(
            BoottimeNanos::from_nanos(9_000_000_000),
            BoottimeNanos::from_nanos(9_100_000_000),
            policy,
        )
        .expect("гиро");
    assert_eq!(nothing.coverage, GyroCoverage::NoData);
}

#[test]
fn gyro_with_non_increasing_time_is_refused_without_writing_anything() {
    let dir = TestDir::new("gyro-order");
    let mut writer = SeriesWriter::create(&dir.series_dir(), default_start("gyro-order")).expect("создать");
    writer
        .append_gyro(&[gyro_sample(1_000), gyro_sample(2_000)])
        .expect("порядок верный");
    let error = writer
        .append_gyro(&[gyro_sample(3_000), gyro_sample(2_500)])
        .expect_err("время назад внутри пачки");
    assert!(matches!(error, SeriesWriteError::GyroOutOfOrder { .. }));
    let error = writer.append_gyro(&[gyro_sample(2_000)]).expect_err("повтор метки");
    assert!(matches!(error, SeriesWriteError::GyroOutOfOrder { .. }));
    // Отказанные пачки не оставили следа.
    assert_eq!(writer.manifest().gyro.samples, 2);
}
