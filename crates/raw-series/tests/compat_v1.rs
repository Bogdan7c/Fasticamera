//! Совместимость формата v1: маленькая эталонная серия лежит в `tests/fixtures/v1_series/`.
//!
//! * `committed_v1_fixture_reads_with_the_expected_values` — читатель разбирает ЗАФИКСИРОВАННЫЕ
//!   байты и находит в них ожидаемые значения. Переименование поля в `camera-contract` или
//!   `shell-contract` (или в самом формате) ломает этот тест: старые серии перестали бы читаться;
//! * `current_writer_reproduces_the_committed_fixture_byte_for_byte` — писатель выдаёт тот же
//!   текст, что в эталоне: формат не дрейфует незаметно;
//! * `regenerate_v1_fixture` — генератор эталона (запускается вручную при осознанном изменении формата: либо вместе
//!   с повышением `FORMAT_VERSION`, либо при ДОБАВОЧНОМ поле с `#[serde(default)]` — тогда версия остаётся 1, а старые
//!   серии читаются: см. `manifest_without_camera_dropped_frames_still_reads_as_zero`).

// В тестах падение (`expect`) и есть способ сообщить о провале, в том числе во вспомогательных функциях.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence, MissingCaptureMeta};
use common::*;
use raw_series::{
    ClosingFacts, FORMAT_MARKER, FORMAT_VERSION, FrameHeader, FrameIndex, GyroCoverage, GyroPolicy, RegionRequest,
    SeriesCompletion, SeriesOrigin, SeriesOutcome, SeriesReader, SeriesTermination, SeriesWriter, SkipReason,
    SkippedFrame, verify,
};
use shell_contract::clock::BoottimeNanos;

/// Потери камеры до раздачи, записанные в эталон (ненулевые, чтобы чтение поля что-то доказывало).
const FIXTURE_CAMERA_DROPPED_FRAMES: u64 = 2;

const FIXTURE_FILES: [&str; 4] = ["series.json", "frames.bin", "frames.jsonl", "gyro.jsonl"];

fn committed_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1_series")
}

/// Кадры эталона: номера потока 0, 1, 3 (кадр 2 пропущен по переполнению очереди).
fn fixture_header(sequence: u64) -> FrameHeader {
    match sequence {
        1 => FrameHeader {
            sequence: FrameSequence(1),
            sensor_timestamp: timestamp_of(1),
            capture: FrameCaptureMeta::Missing {
                reason: MissingCaptureMeta::StreamStopped,
            },
        },
        _ => header_for(sequence),
    }
}

fn write_fixture_series(directory: &Path) {
    let mut start = start_with(
        stream_passport(calibrated_lens_shading()),
        vec![
            RegionRequest::whole_buffer("full"),
            RegionRequest::crop("center", crop_rect()),
        ],
        "fixture-v1",
    );
    start.origin = SeriesOrigin::Shutter;
    let mut writer = SeriesWriter::create(directory, start).expect("создать эталон");
    for sequence in [0u64, 1] {
        writer
            .write_frame(fixture_header(sequence), &buffer_for(sequence))
            .expect("кадр");
    }
    writer
        .record_skip(SkippedFrame {
            sequence: Some(FrameSequence(2)),
            sensor_timestamp: Some(timestamp_of(2)),
            reason: SkipReason::QueueOverflow,
        })
        .expect("пропуск");
    writer.write_frame(fixture_header(3), &buffer_for(3)).expect("кадр 3");
    // Пять показаний гироскопа вокруг кадров: 400 Гц от -10 мс до +60 мс относительно первого кадра.
    writer
        .append_gyro(&gyro_stream(
            FIRST_TIMESTAMP_NANOS - 10_000_000,
            FIRST_TIMESTAMP_NANOS - 10_000_000 + 4 * 2_500_000,
        ))
        .expect("гиро");
    writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: facts(),
            camera_dropped_frames: FIXTURE_CAMERA_DROPPED_FRAMES,
        })
        .expect("закрыть");
}

#[test]
#[ignore = "генератор эталона: запускать вручную при осознанном изменении формата"]
fn regenerate_v1_fixture() {
    let directory = committed_fixture_dir();
    if directory.exists() {
        fs::remove_dir_all(&directory).expect("убрать старый эталон");
    }
    write_fixture_series(&directory);
    let _ = fs::remove_file(directory.join("series.json.tmp"));
    for name in FIXTURE_FILES {
        assert!(directory.join(name).exists(), "эталон без файла {name}");
    }
}

#[test]
fn committed_v1_fixture_reads_with_the_expected_values() {
    let directory = committed_fixture_dir();
    let mut reader = SeriesReader::open(&directory).expect("эталон v1 обязан читаться");
    let manifest = reader.manifest().clone();
    assert_eq!(manifest.format, FORMAT_MARKER);
    assert_eq!(manifest.version, FORMAT_VERSION);
    assert_eq!(manifest.series_id.0, "fixture-v1");
    assert_eq!(manifest.origin, SeriesOrigin::Shutter);
    assert_eq!(manifest.frame_bytes, 232);
    assert_eq!(
        reader.completion(),
        SeriesCompletion::Finished(SeriesOutcome::CompletedWithSkips)
    );
    assert_eq!(manifest.counters.written, 3);
    assert_eq!(manifest.counters.skipped.get(&SkipReason::QueueOverflow), Some(&1));
    assert_eq!(manifest.counters.camera_dropped_frames, FIXTURE_CAMERA_DROPPED_FRAMES);

    // Паспорт потока со всей калибровкой — как его собрал бы ISP.
    let expected_stream = stream_passport(calibrated_lens_shading());
    let frame = reader.read_frame(FrameIndex(2)).expect("кадр 2 (поток 3)");
    assert_eq!(*frame.passport.stream, *expected_stream);
    assert_eq!(frame.passport.sequence, FrameSequence(3));
    assert_eq!(
        frame.passport.sensor_timestamp,
        SensorTimestamp::from_nanos(FIRST_TIMESTAMP_NANOS + 3 * FRAME_INTERVAL_NANOS)
    );
    assert_eq!(frame.passport.capture, header_for(3).capture);
    assert_eq!(frame.region("full").expect("full").bytes, buffer_for(3));
    assert_eq!(
        frame.region("center").expect("center").bytes,
        expected_crop_bytes(&buffer_for(3))
    );

    // Кадр с `Missing`-метой тоже читается как Missing.
    let missing = reader.read_frame(FrameIndex(1)).expect("кадр 1");
    assert_eq!(
        missing.passport.capture,
        FrameCaptureMeta::Missing {
            reason: MissingCaptureMeta::StreamStopped
        }
    );

    // Гироскоп: пять показаний читаются и покрывают окно.
    let from = BoottimeNanos::from_nanos(FIRST_TIMESTAMP_NANOS - 10_000_000);
    let to = BoottimeNanos::from_nanos(FIRST_TIMESTAMP_NANOS);
    let gyro = reader.gyro_between(from, to, GyroPolicy::default()).expect("гиро");
    assert_eq!(gyro.samples.len(), 5);
    assert_eq!(gyro.samples[0], gyro_sample(FIRST_TIMESTAMP_NANOS - 10_000_000));
    assert_eq!(gyro.coverage, GyroCoverage::Full);

    let report = verify(&directory).expect("проверка эталона");
    assert!(report.is_usable(), "проблемы: {:?}", report.problems);
}

#[test]
fn current_writer_reproduces_the_committed_fixture_byte_for_byte() {
    let scratch = TestDir::new("fixture-regen");
    write_fixture_series(&scratch.series_dir());
    for name in FIXTURE_FILES {
        let fresh = fs::read(scratch.series_dir().join(name)).expect("свежий файл");
        let committed = fs::read(committed_fixture_dir().join(name)).expect("эталонный файл");
        assert!(
            fresh == committed,
            "файл {name} отличается от эталона: формат изменился. Если это осознанно — повысьте FORMAT_VERSION и \
             перегенерируйте эталон: cargo test -p raw-series --test compat_v1 -- --ignored regenerate_v1_fixture"
        );
    }
}

/// Серии, записанные до появления поля `camera_dropped_frames`, читаются: поле считается нулём,
/// версия формата остаётся 1 (добавление поля не ломает старые файлы).
#[test]
fn manifest_without_camera_dropped_frames_still_reads_as_zero() {
    let scratch = TestDir::new("fixture-old-manifest");
    let directory = scratch.series_dir();
    fs::create_dir_all(&directory).expect("каталог серии");
    for name in FIXTURE_FILES {
        fs::copy(committed_fixture_dir().join(name), directory.join(name)).expect("копия эталона");
    }
    let manifest_path = directory.join("series.json");
    let text = fs::read_to_string(&manifest_path).expect("манифест эталона");
    let mut manifest: serde_json::Value = serde_json::from_str(&text).expect("манифест — JSON");
    let removed = manifest["counters"]
        .as_object_mut()
        .expect("счётчики — объект")
        .remove("camera_dropped_frames");
    assert!(
        removed.is_some(),
        "в эталоне должно быть поле, иначе тест ничего не проверяет"
    );
    let stripped = serde_json::to_string_pretty(&manifest).expect("манифест без поля");
    fs::write(&manifest_path, stripped).expect("старый манифест");

    let reader = SeriesReader::open(&directory).expect("старый манифест обязан читаться");
    assert_eq!(reader.manifest().version, FORMAT_VERSION);
    assert_eq!(reader.manifest().counters.camera_dropped_frames, 0);
    assert_eq!(reader.manifest().counters.written, 3);
}

/// Каталог серии, записанной ДО появления шага записи кадра и режима записи (настоящие старые
/// байты, не подправленная копия нового формата).
fn legacy_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1_series_legacy")
}

/// Старый манифест без `record_alignment`, `frame_record_bytes` и `frames_io` читается как серия без
/// выравнивания (шаг = длина кадра), версия формата остаётся 1, кадры и проверка целы.
#[test]
fn legacy_manifest_without_record_fields_reads_as_unaligned() {
    let text = fs::read_to_string(legacy_fixture_dir().join("series.json")).expect("манифест старой серии");
    for absent in ["record_alignment", "frame_record_bytes", "frames_io"] {
        assert!(!text.contains(absent), "эталон «до» не должен знать поле {absent}");
    }
    let mut reader = SeriesReader::open(&legacy_fixture_dir()).expect("старая серия обязана читаться");
    let manifest = reader.manifest().clone();
    assert_eq!(manifest.version, FORMAT_VERSION);
    assert_eq!(manifest.record_alignment, 1);
    assert_eq!(manifest.frame_record_bytes, manifest.frame_bytes);
    assert_eq!(manifest.frame_record_bytes, 232);
    assert_eq!(reader.written_frames()[2].offset, 2 * 232);
    let frame = reader.read_frame(FrameIndex(2)).expect("кадр 2");
    assert_eq!(frame.region("full").expect("full").bytes, buffer_for(3));
    let report = verify(&legacy_fixture_dir()).expect("проверка старой серии");
    assert!(report.is_usable(), "проблемы: {:?}", report.problems);
}
