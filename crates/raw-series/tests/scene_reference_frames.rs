//! Кадры-эталоны в сцене (FR124): записаны и читаются байт в байт, запечатаны, порча байта найдена, объём
//! сцены они не расходуют, сцена без эталонов читается как раньше.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod scene_support;

use common::*;
use raw_series::reference::{
    REFERENCE_BYTES_FILE_NAME, REFERENCE_INDEX_FILE_NAME, ReferenceFrameInfo, ReferenceGamut, ReferenceKey,
    ReferencePixelFormat, ReferenceReader, ReferenceRoom, ReferenceSkipReason, ReferenceTransfer, ReferenceWrite,
    ReferenceWriter,
};
use raw_series::scene::{SceneEnding, SceneFrameOutcome, SceneProblem, SceneReadError, SceneWriter, verify_scene};
use scene_support::*;

/// Размер крошечного эталона тестов.
const SIZE: (u32, u32) = (8, 4);

fn info(sequence: u64) -> ReferenceFrameInfo {
    ReferenceFrameInfo {
        key: ReferenceKey {
            sequence,
            sensor_ns: time_of(sequence),
        },
        width: SIZE.0,
        height: SIZE.1,
        format: ReferencePixelFormat::A2b10g10r10Unorm,
        gamut: ReferenceGamut::DisplayP3,
        transfer: ReferenceTransfer::Sdr,
    }
}

fn picture(seed: u8) -> Vec<u8> {
    (0..SIZE.0 * SIZE.1 * 4)
        .map(|index| (index as u8).wrapping_mul(7).wrapping_add(seed))
        .collect()
}

/// Сцена с двумя кадрами сенсора и двумя эталонами; между ними — пропуск с причиной.
fn scene_with_references(directory: &std::path::Path) {
    let mut writer = open_main(directory);
    let mut references = writer.open_reference_track(room(1 << 20, u64::MAX)).unwrap();
    write_plain(&mut writer, MAIN, 0..2);
    assert_eq!(
        references.write_frame(info(0), &picture(1)).unwrap(),
        ReferenceWrite::Written
    );
    references
        .record_skip(info(1).key, ReferenceSkipReason::BuffersBusy)
        .unwrap();
    assert_eq!(
        references.write_frame(info(1), &picture(2)).unwrap(),
        ReferenceWrite::Written
    );
    writer.adopt_reference_track(references);
    finish_stopped(writer, directory);
}

#[test]
fn references_are_read_back_with_their_keys_pixels_and_skips_and_the_scene_stays_usable() {
    let dir = TestDir::new("reference-roundtrip");
    let scene = dir.path().join("scene");
    scene_with_references(&scene);

    let reader = ReferenceReader::open(&scene).unwrap().expect("эталоны есть");
    let infos: Vec<ReferenceFrameInfo> = reader.frames().iter().map(|frame| frame.info).collect();
    assert_eq!(infos, vec![info(0), info(1)]);
    assert_eq!(reader.read_pixels(&reader.frames()[0]).unwrap(), picture(1));
    assert_eq!(reader.read_pixels(&reader.frames()[1]).unwrap(), picture(2));
    assert_eq!(reader.skipped().len(), 1);
    assert_eq!(reader.skipped()[0].key, info(1).key);
    assert_eq!(reader.skipped()[0].reason, ReferenceSkipReason::BuffersBusy);

    let report = verify_scene(&scene).unwrap();
    assert!(report.is_usable(), "{:?}", report.problems);
    let manifest = std::fs::read_to_string(scene.join("series.json")).unwrap();
    assert!(
        manifest.contains(REFERENCE_INDEX_FILE_NAME),
        "индекс эталонов запечатан манифестом"
    );
}

#[test]
fn a_flipped_byte_in_reference_pixels_is_found_by_the_reader_and_by_verification() {
    let dir = TestDir::new("reference-damage");
    let scene = dir.path().join("scene");
    scene_with_references(&scene);
    let pixels_path = scene.join(REFERENCE_BYTES_FILE_NAME);
    let mut bytes = std::fs::read(&pixels_path).unwrap();
    let second_frame = picture(1).len();
    bytes[second_frame + 5] ^= 0x10;
    std::fs::write(&pixels_path, bytes).unwrap();

    let reader = ReferenceReader::open(&scene).unwrap().expect("эталоны есть");
    assert_eq!(reader.read_pixels(&reader.frames()[0]).unwrap(), picture(1));
    assert!(matches!(
        reader.read_pixels(&reader.frames()[1]),
        Err(SceneReadError::Damaged { .. })
    ));
    let report = verify_scene(&scene).unwrap();
    assert!(!report.is_usable());
    assert!(
        report.problems.iter().any(|problem| matches!(problem,
            SceneProblem::FileDamaged { place, .. } if place.file == REFERENCE_BYTES_FILE_NAME)),
        "{:?}",
        report.problems
    );
}

#[test]
fn a_missing_pixel_file_is_a_problem_and_a_scene_without_references_is_read_as_before() {
    let dir = TestDir::new("reference-missing");
    let scene = dir.path().join("scene");
    scene_with_references(&scene);
    std::fs::remove_file(scene.join(REFERENCE_BYTES_FILE_NAME)).unwrap();
    assert!(!verify_scene(&scene).unwrap().is_usable());

    let plain = dir.path().join("plain");
    let mut writer = open_main(&plain);
    write_plain(&mut writer, MAIN, 0..2);
    finish_stopped(writer, &plain);
    assert!(ReferenceReader::open(&plain).unwrap().is_none());
    assert!(verify_scene(&plain).unwrap().is_usable());
    assert!(
        !plain.join(REFERENCE_INDEX_FILE_NAME).exists(),
        "выключено — файлов нет"
    );
}

#[test]
fn reference_bytes_have_their_own_limit_and_never_cost_more_than_it() {
    let dir = TestDir::new("reference-own-limit");
    let one = picture(0).len() as u64;
    let mut references = ReferenceWriter::create(dir.path(), one + one / 2).unwrap();
    assert_eq!(
        references.write_frame(info(0), &picture(1)).unwrap(),
        ReferenceWrite::Written
    );
    assert_eq!(
        references.write_frame(info(1), &picture(2)).unwrap(),
        ReferenceWrite::Skipped(ReferenceSkipReason::ByteLimit)
    );
    assert_eq!(
        std::fs::metadata(dir.path().join(REFERENCE_BYTES_FILE_NAME))
            .unwrap()
            .len(),
        one
    );
    let reader = ReferenceReader::open(dir.path()).unwrap().unwrap();
    assert_eq!(reader.frames().len(), 1);
    assert_eq!(reader.skipped()[0].reason, ReferenceSkipReason::ByteLimit);
}

#[test]
fn references_do_not_shorten_the_scene_and_are_sacrificed_first_when_the_storage_is_tight() {
    let dir = TestDir::new("reference-scene-limit");
    let scene = dir.path().join("scene");
    let reference_bytes = picture(0).len() as u64;
    // Сцене позволено ровно два кадра сенсора; свободного сверх неё — на один эталон.
    let mut writer = SceneWriter::create(&scene, start_with_limits(2 * frame_len(), u64::MAX)).unwrap();
    writer.open_stream(MAIN, camera_source("2")).unwrap();
    let mut references = writer.open_reference_track(room(u64::MAX, reference_bytes)).unwrap();
    write_plain(&mut writer, MAIN, 0..1);
    assert_eq!(
        references.write_frame(info(0), &picture(1)).unwrap(),
        ReferenceWrite::Written
    );
    assert_eq!(writer.capacity().used_bytes, frame_len(), "эталон объём сцены не занял");
    // Второй кадр сенсора помещается, хотя эталон уже записан.
    write_plain(&mut writer, MAIN, 1..2);
    assert_eq!(
        writer.write_frame(MAIN, plain_header(2), &pixels(MAIN, 2)).unwrap(),
        SceneFrameOutcome::SceneFull
    );
    assert_eq!(
        references.write_frame(info(1), &picture(2)).unwrap(),
        ReferenceWrite::Skipped(ReferenceSkipReason::SceneLimit)
    );
    writer.adopt_reference_track(references);
    let summary = finish_with(writer, &scene, SceneEnding::SizeLimit);
    assert_eq!(summary.counters.written, 2);
    assert!(verify_scene(&scene).unwrap().is_usable());
}

fn room(own_limit_bytes: u64, spare_bytes: u64) -> ReferenceRoom {
    ReferenceRoom {
        own_limit_bytes,
        spare_bytes,
    }
}

#[test]
fn a_wrong_length_is_refused_and_an_unfinished_index_line_is_dropped() {
    let dir = TestDir::new("reference-abandoned");
    let mut references = ReferenceWriter::create(dir.path(), u64::MAX).unwrap();
    assert!(references.write_frame(info(0), &picture(1)[1..]).is_err());
    references.write_frame(info(0), &picture(1)).unwrap();
    references.write_frame(info(1), &picture(2)).unwrap();
    drop(references);
    let index = dir.path().join(REFERENCE_INDEX_FILE_NAME);
    let text = std::fs::read(&index).unwrap();
    std::fs::write(&index, &text[..text.len() - 7]).unwrap();

    let reader = ReferenceReader::open(dir.path()).unwrap().unwrap();
    assert_eq!(reader.frames().len(), 1, "оборванная строка не кадр");
    assert_eq!(reader.read_pixels(&reader.frames()[0]).unwrap(), picture(1));
}
