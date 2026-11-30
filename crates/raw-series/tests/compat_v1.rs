//! Совместимость формата v1. Эталонные серии лежат в `tests/fixtures/`:
//! * `v1_series/` — ЗАМОРОЖЕННЫЕ байты серии до счётчиков исчерпаний пула и потерь камеры (тогда число
//!   исчерпаний пула писалось под ключом `camera_dropped_frames`). Не перегенерируется никогда: это
//!   доказательство, что старые серии владельца читаются как есть;
//! * `v1_series_legacy/` — ещё более ранние байты (до шага записи кадра), тоже заморожены;
//! * `v1_series_current/` — то, что пишет текущий писатель (дрейф формата ловится по нему).
//!
//! Тесты:
//! * `committed_v1_fixture_reads_with_the_expected_values` — читатель разбирает замороженные байты
//!   `v1_series` и находит в них ожидаемые значения. Переименование поля в `camera-contract` или
//!   `shell-contract` (или в самом формате) ломает этот тест: старые серии перестали бы читаться;
//! * `current_writer_reproduces_the_current_fixture_byte_for_byte` — писатель выдаёт тот же
//!   текст, что в `v1_series_current`: формат не дрейфует незаметно;
//! * `regenerate_current_v1_fixture` — генератор `v1_series_current` (запускается вручную при осознанном
//!   изменении формата: либо вместе с повышением `FORMAT_VERSION`, либо при ДОБАВОЧНОМ поле с
//!   `#[serde(default)]` — тогда версия остаётся 1, а старые серии читаются, что доказывают тесты на
//!   замороженных эталонах).

// В тестах падение (`expect`) и есть способ сообщить о провале, в том числе во вспомогательных функциях.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence, MissingCaptureMeta};
use common::*;
use raw_series::verify::VerifyWarning;
use raw_series::{
    CameraLostFrames, ClosingFacts, FORMAT_MARKER, FORMAT_VERSION, FrameHeader, FrameIndex, GyroCoverage, GyroPolicy,
    RegionRequest, SeriesCompletion, SeriesOrigin, SeriesOutcome, SeriesReader, SeriesTermination, SeriesWriter,
    SkipReason, SkippedFrame, verify,
};
use shell_contract::clock::BoottimeNanos;

/// Исчерпаний пула в замороженном эталоне `v1_series`: записаны под старым ключом `camera_dropped_frames`.
const FROZEN_FIXTURE_POOL_EXHAUSTIONS: u64 = 2;
/// Исчерпаний пула и потерь камеры в эталоне текущего писателя (ненулевые, чтобы чтение что-то доказывало).
const CURRENT_FIXTURE_POOL_EXHAUSTIONS: u64 = 2;
const CURRENT_FIXTURE_CAMERA_LOST_FRAMES: u64 = 1;

const FIXTURE_FILES: [&str; 4] = ["series.json", "frames.bin", "frames.jsonl", "gyro.jsonl"];

/// Замороженный эталон: старые байты, не перегенерируются.
fn committed_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1_series")
}

/// Эталон текущего писателя (перегенерируется только при осознанном изменении формата).
fn current_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1_series_current")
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
            reader_pool_exhaustions: CURRENT_FIXTURE_POOL_EXHAUSTIONS,
            camera_lost_frames: CameraLostFrames::Counted(CURRENT_FIXTURE_CAMERA_LOST_FRAMES),
        })
        .expect("закрыть");
}

#[test]
#[ignore = "генератор эталона: запускать вручную при осознанном изменении формата"]
fn regenerate_current_v1_fixture() {
    let directory = current_fixture_dir();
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
    // Старый ключ `camera_dropped_frames` читается как исчерпания пула (им число и было), а потерь камеры
    // в старой серии не считали — это «не считалось», а не ноль.
    assert_eq!(
        manifest.counters.reader_pool_exhaustions,
        FROZEN_FIXTURE_POOL_EXHAUSTIONS
    );
    assert_eq!(manifest.counters.camera_lost_frames, CameraLostFrames::NotCounted);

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
    assert_eq!(report.reader_pool_exhaustions, FROZEN_FIXTURE_POOL_EXHAUSTIONS);
    assert_eq!(report.camera_lost_frames, CameraLostFrames::NotCounted);
    assert!(
        report.warnings.contains(&VerifyWarning::ReaderPoolExhausted {
            count: FROZEN_FIXTURE_POOL_EXHAUSTIONS
        }),
        "предупреждения: {:?}",
        report.warnings
    );
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| matches!(warning, VerifyWarning::CameraLostFrames { .. })),
        "у старой серии потерь не считали — и предупреждать о них не о чем: {:?}",
        report.warnings
    );
}

#[test]
fn current_writer_reproduces_the_current_fixture_byte_for_byte() {
    let scratch = TestDir::new("fixture-regen");
    write_fixture_series(&scratch.series_dir());
    for name in FIXTURE_FILES {
        let fresh = fs::read(scratch.series_dir().join(name)).expect("свежий файл");
        let committed = fs::read(current_fixture_dir().join(name)).expect("эталонный файл");
        assert!(
            fresh == committed,
            "файл {name} отличается от эталона: формат изменился. Если это осознанно — повысьте FORMAT_VERSION и \
             перегенерируйте эталон: cargo test -p raw-series --test compat_v1 -- --ignored regenerate_current_v1_fixture"
        );
    }
}

/// Новая серия пишет оба счётчика под НОВЫМИ ключами, старого ключа в ней нет, и читается обратно.
#[test]
fn current_fixture_carries_both_stream_counters_under_new_keys() {
    let text = fs::read_to_string(current_fixture_dir().join("series.json")).expect("манифест эталона");
    let manifest: serde_json::Value = serde_json::from_str(&text).expect("манифест — JSON");
    let counters = &manifest["counters"];
    assert_eq!(counters["reader_pool_exhaustions"], CURRENT_FIXTURE_POOL_EXHAUSTIONS);
    assert_eq!(
        counters["camera_lost_frames"],
        serde_json::json!({ "counted": CURRENT_FIXTURE_CAMERA_LOST_FRAMES })
    );
    assert!(
        counters.get("camera_dropped_frames").is_none(),
        "старый ключ новый писатель не пишет: {counters}"
    );

    let reader = SeriesReader::open(&current_fixture_dir()).expect("эталон читается");
    let read_back = &reader.manifest().counters;
    assert_eq!(read_back.reader_pool_exhaustions, CURRENT_FIXTURE_POOL_EXHAUSTIONS);
    assert_eq!(
        read_back.camera_lost_frames,
        CameraLostFrames::Counted(CURRENT_FIXTURE_CAMERA_LOST_FRAMES)
    );
}

/// Серии, записанные до появления любого счётчика потока (нет ни старого `camera_dropped_frames`, ни
/// новых ключей), читаются: исчерпаний пула — 0 (как и раньше), потери камеры — «не считалось»;
/// версия формата остаётся 1 (добавление полей не ломает старые файлы).
#[test]
fn manifest_without_any_stream_counter_reads_as_zero_exhaustions_and_uncounted_losses() {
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
    assert_eq!(reader.manifest().counters.reader_pool_exhaustions, 0);
    assert_eq!(
        reader.manifest().counters.camera_lost_frames,
        CameraLostFrames::NotCounted
    );
    assert_eq!(reader.manifest().counters.written, 3);
}

/// Ключ старого имени и ключ нового — одно и то же поле (`alias`). Манифест с ОБОИМИ ключами писатель
/// не создаёт никогда; если его собрать руками, читатель отказывает (serde: повтор поля), а не выбирает
/// молча одно из двух чисел.
#[test]
fn manifest_with_both_old_and_new_pool_keys_is_refused_not_guessed() {
    let scratch = TestDir::new("fixture-both-pool-keys");
    let directory = scratch.series_dir();
    fs::create_dir_all(&directory).expect("каталог серии");
    for name in FIXTURE_FILES {
        fs::copy(committed_fixture_dir().join(name), directory.join(name)).expect("копия эталона");
    }
    let manifest_path = directory.join("series.json");
    let text = fs::read_to_string(&manifest_path).expect("манифест эталона");
    let mut manifest: serde_json::Value = serde_json::from_str(&text).expect("манифест — JSON");
    manifest["counters"]
        .as_object_mut()
        .expect("счётчики — объект")
        .insert("reader_pool_exhaustions".to_owned(), serde_json::json!(5));
    fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).expect("JSON")).expect("манифест");

    // Отказ чтения serde «duplicate field», а не выбор одного из двух чисел: писатели оба ключа не пишут
    // никогда, такой манифест — порча, и угадывать, какое число верное, нельзя.
    let Err(error) = SeriesReader::open(&directory) else {
        panic!("два ключа одного поля должны дать отказ, а не догадку");
    };
    let message = format!("{error:?}");
    assert!(
        message.contains("duplicate field `reader_pool_exhaustions`"),
        "отказ должен называть повтор поля: {message}"
    );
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
    // Старый ключ `camera_dropped_frames` и тут — исчерпания пула; потерь камеры не считали.
    assert_eq!(manifest.counters.reader_pool_exhaustions, 2);
    assert_eq!(manifest.counters.camera_lost_frames, CameraLostFrames::NotCounted);
    let report = verify(&legacy_fixture_dir()).expect("проверка старой серии");
    assert!(report.is_usable(), "проблемы: {:?}", report.problems);
}
