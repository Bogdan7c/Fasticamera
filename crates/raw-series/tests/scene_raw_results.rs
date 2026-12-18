//! Полный ответ камеры на кадр («капля») и описание камеры целиком: те же байты на выходе, что на входе; порча,
//! обрезание и пропажа файла называются с местом; оборванная сцена читается вместе с каплями.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod damage_support;
mod scene_support;

use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence};
use damage_support::*;
use raw_series::scene::synthetic::{SyntheticContent, SyntheticScenePlan, camera_description_blob, raw_result_blob};
use raw_series::scene::{SceneFrameOutcome, SceneProblem, SceneReadError, SceneWarning, SceneWriter};
use scene_support::*;

/// Раскладка капли из `FORMAT.md`, разобранная независимо от генератора: тест проверяет, что документ и файл
/// говорят об одном. Возвращает число записей.
fn walk_blob_layout(blob: &[u8]) -> usize {
    assert_eq!(&blob[..4], b"FCMD", "метка раскладки");
    assert_eq!(blob[4], 1, "версия раскладки");
    assert_eq!(&blob[5..8], &[0, 0, 0], "три нулевых байта");
    let records = u32::from_le_bytes(blob[8..12].try_into().unwrap()) as usize;
    let mut position = 12;
    for _ in 0..records {
        let entry_type = blob[position + 4];
        let count = u32::from_le_bytes(blob[position + 5..position + 9].try_into().unwrap()) as usize;
        let size = match entry_type {
            0 => 1,
            1 | 2 => 4,
            3..=5 => 8,
            other => panic!("неизвестный тип записи {other}"),
        };
        position += 9 + count * size;
    }
    assert_eq!(
        position,
        blob.len(),
        "записи занимают капли ровно, без хвоста и без нехватки"
    );
    records
}

/// Пишет кадр с каплей и требует, чтобы он встал под своим номером.
fn write_with_blob(writer: &mut SceneWriter, sequence: u64, blob: &[u8]) {
    let outcome = writer
        .write_frame_with_raw_result(MAIN, plain_header(sequence), &pixels(MAIN, sequence), blob)
        .expect("кадр принят");
    assert_eq!(outcome, SceneFrameOutcome::Written(raw_series::FrameIndex(sequence)));
}

#[test]
fn every_frame_with_a_camera_result_gives_back_the_exact_blob_and_no_other_frame_has_one() {
    let scene = everything_scene("raw-results-roundtrip");
    let mut reader = open_reader(&scene.path);
    let mut with_blob = 0;
    let mut without_blob = 0;
    for stream in [MAIN, SECONDARY] {
        for (index, truth) in scene.truth.frames_of(stream).iter().enumerate() {
            let frame = reader
                .frame(stream, raw_series::FrameIndex(index as u64))
                .expect("кадр");
            match truth.header.frame.capture {
                FrameCaptureMeta::Paired(_) => {
                    let blob = frame.raw_result.as_ref().expect("у кадра с ответом камеры есть капля");
                    let expected = raw_result_blob(stream, truth.header.frame.sequence);
                    assert_eq!(blob.length(), expected.len() as u64);
                    let read = blob.read().expect("капля цела");
                    assert_eq!(read, expected, "{stream:?} кадр {index}: чужая или искажённая капля");
                    assert_eq!(walk_blob_layout(&read), 5);
                    with_blob += 1;
                }
                FrameCaptureMeta::Missing { .. } => {
                    assert!(frame.raw_result.is_none(), "у кадра без ответа камеры капли нет");
                    without_blob += 1;
                }
            }
        }
    }
    assert!(with_blob > 10, "{with_blob}");
    assert!(without_blob >= 1, "в сцене «всё сразу» есть кадр без ответа камеры");
    let report = verify(&scene.path);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
}

#[test]
fn camera_descriptions_come_back_byte_for_byte_and_an_unknown_camera_has_none() {
    let scene = everything_scene("camera-descriptions");
    let reader = open_reader(&scene.path);
    for camera in ["1", "2", "3"] {
        let read = reader
            .camera_description(camera)
            .expect("описание цело")
            .expect("описание есть");
        assert_eq!(read, camera_description_blob(camera), "камера {camera}");
        assert!(walk_blob_layout(&read) >= 3);
    }
    assert_eq!(reader.camera_description("9").expect("ответ без ошибки"), None);
    assert_eq!(reader.facts().cameras.len(), 3);
}

#[test]
fn damaged_blob_is_named_with_its_frame_and_place_and_the_other_frames_stay_readable() {
    let scene = everything_scene("raw-results-damage");
    let site = site_of(&scene.path, MAIN, 6);
    let mut reader = open_reader(&scene.path);
    let place = reader
        .frame(MAIN, raw_series::FrameIndex(6))
        .unwrap()
        .raw_result
        .unwrap()
        .place();
    let offset = match place.location {
        raw_series::Location::Offset(offset) => offset,
        other => panic!("у капли место — смещение, а не {other:?}"),
    };
    flip_byte(&scene.path.join(&site.results_file), offset + 3, 0x40);

    let report = verify(&scene.path);
    assert!(!report.is_usable());
    let named: Vec<_> = report
        .problems
        .iter()
        .filter_map(|problem| match problem {
            SceneProblem::RawResultDamaged {
                stream, frame, place, ..
            } => Some((*stream, frame.0, place.file.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(named, [(MAIN, 6, site.results_file.clone())], "{:?}", report.problems);

    let mut reader = open_reader(&scene.path);
    let error = reader
        .frame(MAIN, raw_series::FrameIndex(6))
        .unwrap()
        .raw_result
        .unwrap()
        .read()
        .unwrap_err();
    assert!(matches!(error, SceneReadError::RawResultDamaged { .. }), "{error:?}");
    // Соседний кадр цел, и его капля читается; байты самого кадра тоже целы.
    let neighbour = reader.frame(MAIN, raw_series::FrameIndex(7)).unwrap();
    assert!(neighbour.raw_result.unwrap().read().is_ok());
    assert!(
        reader
            .frame(MAIN, raw_series::FrameIndex(6))
            .unwrap()
            .bytes
            .read_regions()
            .is_ok()
    );
}

#[test]
fn cut_results_file_and_vanished_results_file_are_named_problems() {
    let scene = everything_scene("raw-results-truncated");
    let site = site_of(&scene.path, MAIN, 6);
    let path = scene.path.join(&site.results_file);
    let original = read_bytes(&path);

    cut_tail(&path, 5);
    let report = verify(&scene.path);
    assert!(!report.is_usable());
    assert!(
        report
            .problems
            .iter()
            .any(|problem| problem_file(problem) == Some(site.results_file.as_str())),
        "{:?}",
        report.problems
    );
    let last_in_segment = report.problems.iter().any(
        |problem| matches!(problem, SceneProblem::RawResultDamaged { place, .. } if place.file == site.results_file),
    );
    assert!(
        last_in_segment,
        "обрезана последняя капля сегмента: она названа: {:?}",
        report.problems
    );

    std::fs::remove_file(&path).expect("убрать файл");
    let report = verify(&scene.path);
    assert!(!report.is_usable());
    assert!(
        report
            .problems
            .iter()
            .any(|problem| problem_file(problem) == Some(site.results_file.as_str())),
        "{:?}",
        report.problems
    );
    let mut reader = open_reader(&scene.path);
    let error = reader
        .frame(MAIN, raw_series::FrameIndex(6))
        .unwrap()
        .raw_result
        .unwrap()
        .read()
        .unwrap_err();
    assert!(
        matches!(&error, SceneReadError::FileAbsent { name } if *name == site.results_file),
        "{error:?}"
    );
    std::fs::write(&path, original).expect("вернуть файл");
    assert!(verify(&scene.path).is_usable());
}

#[test]
fn damaged_camera_description_is_named_and_refused_when_read() {
    let scene = everything_scene("camera-description-damage");
    let path = scene.path.join("camera-2.description.bin");
    let original = read_bytes(&path);
    flip_byte(&path, 20, 0x08);
    let report = verify(&scene.path);
    assert!(!report.is_usable());
    assert!(
        report
            .problems
            .iter()
            .any(|problem| problem_file(problem) == Some("camera-2.description.bin")),
        "{:?}",
        report.problems
    );
    assert!(open_reader(&scene.path).camera_description("2").is_err());
    // Другие описания читаются.
    assert!(open_reader(&scene.path).camera_description("3").unwrap().is_some());

    std::fs::write(&path, &original).unwrap();
    cut_tail(&path, 3);
    assert!(!verify(&scene.path).is_usable());
    std::fs::write(&path, &original).unwrap();
    assert!(verify(&scene.path).is_usable());
}

#[test]
fn writer_refuses_empty_blobs_and_repeated_or_empty_descriptions_without_leaving_a_trace() {
    let dir = common::TestDir::new("raw-results-refusals");
    let scene = dir.path().join("scene");
    let mut writer = open_main(&scene);
    write_ok(&mut writer, MAIN, plain_header(0));
    writer
        .store_camera_description("2", b"FCMD1234")
        .expect("описание принято");

    let bytes = pixels(MAIN, 1);
    assert_refused(&scene, "RawResultEmpty", || {
        writer.write_frame_with_raw_result(MAIN, plain_header(1), &bytes, &[])
    });
    assert_refused(&scene, "CameraDescriptionAlreadyStored", || {
        writer.store_camera_description("2", b"other").map(drop)
    });
    assert_refused(&scene, "CameraDescriptionEmpty", || {
        writer.store_camera_description("3", &[])
    });
    assert_refused(&scene, "InvalidCameraName", || {
        writer.store_camera_description("../x", b"x")
    });
    // Отказы не отравили писатель: кадр с каплей записывается следом и становится кадром номер 1.
    let outcome = writer
        .write_frame_with_raw_result(MAIN, plain_header(1), &bytes, b"FCMD-blob")
        .expect("кадр с каплей");
    assert_eq!(outcome, SceneFrameOutcome::Written(raw_series::FrameIndex(1)));
    finish_stopped(writer, &scene);
    let mut reader = open_reader(&scene);
    assert_eq!(reader.frame_count(MAIN).unwrap(), 2);
    assert!(
        reader
            .frame(MAIN, raw_series::FrameIndex(0))
            .unwrap()
            .raw_result
            .is_none()
    );
    assert_eq!(
        reader
            .frame(MAIN, raw_series::FrameIndex(1))
            .unwrap()
            .raw_result
            .unwrap()
            .read()
            .unwrap(),
        b"FCMD-blob"
    );
    assert_eq!(reader.camera_description("2").unwrap().unwrap(), b"FCMD1234");
}

/// Сцена, брошенная без закрытия, с каплями: читается до последнего целого кадра и несёт его каплю.
#[test]
fn abandoned_scene_reads_every_frame_with_its_blob_and_cuts_a_torn_last_blob() {
    let dir = common::TestDir::new("raw-results-abandoned");
    let scene = dir.path().join("scene");
    {
        let mut writer = open_main(&scene);
        for sequence in 0..6u64 {
            let blob = raw_result_blob(MAIN, FrameSequence(sequence));
            write_with_blob(&mut writer, sequence, &blob);
        }
        // Писатель брошен без `finish`: манифеста с итогом нет.
    }
    let mut reader = open_reader(&scene);
    assert_eq!(reader.frame_count(MAIN).unwrap(), 6);
    for sequence in 0..6u64 {
        let frame = reader.frame(MAIN, raw_series::FrameIndex(sequence)).unwrap();
        let read = frame.raw_result.expect("капля есть").read().expect("капля цела");
        assert_eq!(read, raw_result_blob(MAIN, FrameSequence(sequence)));
    }
    let report = verify(&scene);
    assert_eq!(
        report.problems,
        vec![SceneProblem::AbandonedWithoutOutcome],
        "{:?}",
        report.problems
    );

    // Хвост файла ответов обрезан: последний кадр целиком не дошёл, остальные целы.
    let results_file = std::fs::read_dir(&scene)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".results.bin"))
        .last()
        .expect("файл ответов");
    cut_tail(&scene.join(&results_file), 4);
    let mut reader = open_reader(&scene);
    // Оборвана только последняя капля: пять кадров целы вместе со своими каплями, шестой отброшен целиком.
    assert_eq!(reader.frame_count(MAIN).unwrap(), 5);
    for index in 0..5 {
        let blob = reader
            .frame(MAIN, raw_series::FrameIndex(index))
            .unwrap()
            .raw_result
            .unwrap();
        assert_eq!(
            blob.read().unwrap(),
            raw_result_blob(MAIN, FrameSequence(index)),
            "кадр {index}"
        );
    }
    let dropped: Vec<&str> = reader
        .warnings()
        .iter()
        .filter_map(|warning| match warning {
            SceneWarning::TailDropped { place, .. } => Some(place.file.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(dropped, [results_file.as_str()], "{:?}", reader.warnings());
}

/// Описание камеры пишется до первого кадра: у брошенной сцены оно есть и читается.
#[test]
fn abandoned_scene_still_gives_the_camera_descriptions_written_at_its_start() {
    let dir = common::TestDir::new("camera-description-abandoned");
    let scene = dir.path().join("scene");
    {
        let mut writer = open_main(&scene);
        writer
            .store_camera_description("2", &camera_description_blob("2"))
            .unwrap();
        writer
            .store_camera_description("3", &camera_description_blob("3"))
            .unwrap();
        write_plain(&mut writer, MAIN, 0..2);
    }
    let reader = open_reader(&scene);
    let names: Vec<String> = reader
        .facts()
        .cameras
        .iter()
        .map(|camera| camera.camera.to_string())
        .collect();
    assert_eq!(names, ["2", "3"]);
    assert_eq!(
        reader.camera_description("2").unwrap().unwrap(),
        camera_description_blob("2")
    );
    assert_eq!(
        reader.camera_description("3").unwrap().unwrap(),
        camera_description_blob("3")
    );
    assert_eq!(reader.camera_description("1").unwrap(), None);
}

/// Хвост файла ответов за последней целой каплей — не ошибка: капли читаются по индексу.
#[test]
fn trailing_bytes_after_the_last_blob_of_an_abandoned_scene_do_not_cut_the_frame() {
    let dir = common::TestDir::new("raw-results-tail");
    let scene = dir.path().join("scene");
    {
        let mut writer = open_main(&scene);
        for sequence in 0..3u64 {
            let blob = raw_result_blob(MAIN, FrameSequence(sequence));
            write_with_blob(&mut writer, sequence, &blob);
        }
    }
    let results_file = "main-0000.results.bin";
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(scene.join(results_file))
        .unwrap()
        .write_all(&[1, 2, 3, 4, 5])
        .unwrap();
    let mut reader = open_reader(&scene);
    assert_eq!(reader.frame_count(MAIN).unwrap(), 3);
    assert!(
        reader
            .frame(MAIN, raw_series::FrameIndex(2))
            .unwrap()
            .raw_result
            .unwrap()
            .read()
            .is_ok()
    );
}

#[test]
fn a_plan_without_raw_results_writes_frames_without_blobs() {
    let plan = SyntheticScenePlan {
        content: SyntheticContent {
            raw_results: false,
            ..SyntheticContent::ALL
        },
        ..SyntheticScenePlan::everything(scene_id("no-blobs"))
    };
    let scene = scene_from_plan("no-blobs", &plan);
    let mut reader = open_reader(&scene.path);
    for index in 0..reader.frame_count(MAIN).unwrap() {
        assert!(
            reader
                .frame(MAIN, raw_series::FrameIndex(index))
                .unwrap()
                .raw_result
                .is_none()
        );
    }
    assert!(verify(&scene.path).problems.is_empty());
}
