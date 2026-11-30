//! Тесты следящего за совмещением на синтетической серии с известным сдвигом: настоящее чтение серии, настоящая
//! распаковка RAW10, настоящая пирамида и совмещение модуля движения, правила памяти.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение"
)]

use std::path::Path;

use camera_motion::{MotionProvenance, StreamEpoch};
use raw_series::events::FrameIndex;
use raw_series::reader::SeriesReader;

use super::motion_series::{GyroRecording, MotionSeriesSpec, test_profile, write_motion_series};
use super::setup::{LoadedMotionProfile, SeriesMotion};
use super::side_reader::SideReader;
use super::tracker::{AlignmentResult, AlignmentTracker, CurrentFrame};
use crate::engine::alignment_api::{
    AfterSeek, AlignmentNumbers, AlignmentOutcome, AlignmentUnavailable, NoPreviousReason, PreviousFrameOrigin,
};
use crate::frame_params::ShadingPolicy;
use crate::test_series::TestDir;

/// Допуск на найденный сдвиг у оптической оси, пиксели буфера. Замер на этой синтетике (шум ±2 кода): ошибка около
/// 0,02 px; 0,1 — пятикратный запас на другие сцены, но втрое жёстче прежних 0,3 и достаточно, чтобы поймать сдвиг
/// на пол-пикселя уровня (центры пикселей) или потерянный знак.
pub const SHIFT_TOLERANCE_PX: f64 = 0.1;

fn tracker_for(directory: &Path, profile: &LoadedMotionProfile, after_seek: AfterSeek) -> AlignmentTracker {
    let reader = SeriesReader::open(directory).unwrap();
    let motion = SeriesMotion::build(profile, reader.manifest(), ShadingPolicy::AsProduct, StreamEpoch(1));
    AlignmentTracker::new(motion, SideReader::new(directory.to_owned()), after_seek)
}

/// Кадр `index` серии, поданный трекеру так же, как его подаёт `run_frame`.
fn analyze(tracker: &mut AlignmentTracker, directory: &Path, index: u64) -> AlignmentResult {
    let mut reader = SeriesReader::open(directory).unwrap();
    let recorded = reader.read_frame(FrameIndex(index)).unwrap();
    tracker.analyze(&CurrentFrame {
        index,
        passport: &recorded.passport,
        region: recorded.region("full").unwrap(),
        gap_before: None,
    })
}

fn measured(result: &AlignmentResult) -> &AlignmentNumbers {
    match &result.report.outcome {
        AlignmentOutcome::Measured(numbers) => numbers,
        other => panic!("ждали ответ модуля, а вышло {other:?}"),
    }
}

#[test]
fn a_known_shift_is_found_and_the_alignment_makes_the_difference_much_smaller() {
    let dir = TestDir::new("motion-known-shift");
    let offsets = [(0, 0), (8, 4), (14, -2), (14, -2)];
    let directory = write_motion_series(
        dir.path(),
        "20261130-100000_cam2",
        &MotionSeriesSpec::with_offsets(&offsets),
    );
    let profile = test_profile(dir.path());
    let mut tracker = tracker_for(&directory, &profile, AfterSeek::default());

    // Первый кадр серии: сравнивать не с чем, картинки нет.
    let first = analyze(&mut tracker, &directory, 0);
    assert_eq!(
        first.report.outcome,
        AlignmentOutcome::NoPreviousFrame(NoPreviousReason::FirstFrameOfSeries)
    );
    assert!(first.report.previous.is_none() && first.planes.is_none());
    assert_eq!(tracker.remembered_frame(), Some(0));

    for (index, expected) in [(1_u64, (8.0, 4.0)), (2, (6.0, -6.0)), (3, (0.0, 0.0))] {
        let result = analyze(&mut tracker, &directory, index);
        let previous = result.report.previous.expect("прошлый кадр есть");
        assert_eq!(
            (previous.index, previous.origin),
            (index - 1, PreviousFrameOrigin::KeptFromPlayback)
        );
        let numbers = measured(&result);
        // Сдвиг середины кадра = заложенная разность окон; знак: окно ушло вправо — точка цели лежит правее в опорном.
        let shift = numbers.final_center_shift;
        assert!(
            (shift.dx - expected.0).abs() < SHIFT_TOLERANCE_PX && (shift.dy - expected.1).abs() < SHIFT_TOLERANCE_PX,
            "кадр {index}: заложено {expected:?}, найдено ({}, {})",
            shift.dx,
            shift.dy
        );
        // Гироскоп покоя ничего не предсказывает, а сдвиг нашла картинка.
        assert_eq!(numbers.provenance, MotionProvenance::GyroRefinedByImage);
        assert!(numbers.gyro_center_shift.unwrap().length() < 0.01);
        let tiles = numbers.tiles.expect("картинка участвовала в ответе");
        assert!(
            tiles.inliers * 2 >= tiles.total && tiles.usable <= tiles.total,
            "{tiles:?}"
        );
        let means = numbers.difference;
        assert!(means.compared_pixels > 100_000, "сравнено {}", means.compared_pixels);
        if expected != (0.0, 0.0) {
            // Мера «стало лучше»: без совмещения контуры не совпадают, с ним остаётся только шум.
            assert!(
                means.aligned_percent * 3.0 < means.unaligned_percent,
                "кадр {index}: с совмещением {} %, без {} %",
                means.aligned_percent,
                means.unaligned_percent
            );
        }
        assert!(result.planes.is_some());
    }
}

#[test]
fn without_gyro_samples_the_answer_comes_from_the_picture_alone() {
    let dir = TestDir::new("motion-no-gyro");
    let mut spec = MotionSeriesSpec::with_offsets(&[(0, 0), (10, -6)]);
    spec.gyro = GyroRecording::None;
    let directory = write_motion_series(dir.path(), "20261130-100100_cam2", &spec);
    let mut tracker = tracker_for(&directory, &test_profile(dir.path()), AfterSeek::default());
    analyze(&mut tracker, &directory, 0);
    let result = analyze(&mut tracker, &directory, 1);
    let numbers = measured(&result);
    assert_eq!(numbers.provenance, MotionProvenance::ImageOnly);
    assert!(
        numbers.gyro_center_shift.is_none(),
        "гироскопа нет, сдвига по нему тоже"
    );
    assert!((numbers.final_center_shift.dx - 10.0).abs() < SHIFT_TOLERANCE_PX);
    assert!((numbers.final_center_shift.dy + 6.0).abs() < SHIFT_TOLERANCE_PX);
}

#[test]
fn a_seek_resets_the_remembered_frame_and_the_previous_one_is_read_from_disk() {
    let dir = TestDir::new("motion-seek");
    let offsets = [(0, 0), (4, 0), (8, 0), (12, 0), (16, 0)];
    let directory = write_motion_series(
        dir.path(),
        "20261130-100200_cam2",
        &MotionSeriesSpec::with_offsets(&offsets),
    );
    let profile = test_profile(dir.path());
    let mut tracker = tracker_for(&directory, &profile, AfterSeek::ReadPreviousFromDisk);
    analyze(&mut tracker, &directory, 0);
    analyze(&mut tracker, &directory, 1);
    assert_eq!(tracker.remembered_frame(), Some(1));

    // Перемотка на кадр 4: память (кадр 1) чужая, прошлый кадр 3 читается с диска, и ответ всё равно верный.
    let after_seek = analyze(&mut tracker, &directory, 4);
    let previous = after_seek.report.previous.unwrap();
    assert_eq!(
        (previous.index, previous.origin),
        (3, PreviousFrameOrigin::ReadFromDisk)
    );
    assert!((measured(&after_seek).final_center_shift.dx - 4.0).abs() < SHIFT_TOLERANCE_PX);
    assert_eq!(
        tracker.remembered_frame(),
        Some(4),
        "теперь прошлым для кадра 5 будет кадр 4"
    );

    // Шаг назад: кадр 2 после кадра 4 — тоже не подряд.
    let stepped_back = analyze(&mut tracker, &directory, 2);
    let previous = stepped_back.report.previous.unwrap();
    assert_eq!(
        (previous.index, previous.origin),
        (1, PreviousFrameOrigin::ReadFromDisk)
    );
    // И подряд снова держится в памяти.
    let next = analyze(&mut tracker, &directory, 3);
    assert_eq!(
        next.report.previous.unwrap().origin,
        PreviousFrameOrigin::KeptFromPlayback
    );
}

#[test]
fn the_strict_rule_leaves_no_previous_frame_after_a_seek_until_frames_run_in_order() {
    let dir = TestDir::new("motion-strict");
    let directory = write_motion_series(
        dir.path(),
        "20261130-100300_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0), (4, 0), (8, 0), (12, 0)]),
    );
    let mut tracker = tracker_for(&directory, &test_profile(dir.path()), AfterSeek::NoPrevious);
    analyze(&mut tracker, &directory, 0);
    let sought = analyze(&mut tracker, &directory, 2);
    assert_eq!(
        sought.report.outcome,
        AlignmentOutcome::NoPreviousFrame(NoPreviousReason::AfterSeek)
    );
    assert!(sought.planes.is_none());
    // Память после перемотки — сам кадр 2: следующий по порядку находит ответ.
    let in_order = analyze(&mut tracker, &directory, 3);
    assert!((measured(&in_order).final_center_shift.dx - 4.0).abs() < SHIFT_TOLERANCE_PX);
}

#[test]
fn the_same_frame_again_reuses_the_answer_and_a_forgotten_memory_starts_over() {
    let dir = TestDir::new("motion-same-frame");
    let directory = write_motion_series(
        dir.path(),
        "20261130-100400_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0), (6, 2), (6, 2)]),
    );
    let mut tracker = tracker_for(&directory, &test_profile(dir.path()), AfterSeek::default());
    analyze(&mut tracker, &directory, 0);
    let first = analyze(&mut tracker, &directory, 1);
    let again = analyze(&mut tracker, &directory, 1);
    assert_eq!(first.generation, again.generation, "тот же кадр не пересчитывается");
    assert_eq!(first.report, again.report);
    assert!(std::sync::Arc::ptr_eq(
        first.planes.as_ref().unwrap(),
        again.planes.as_ref().unwrap()
    ));
    assert_eq!(tracker.remembered_frame(), Some(1));

    tracker.forget();
    assert_eq!(tracker.remembered_frame(), None);
    let recomputed = analyze(&mut tracker, &directory, 1);
    assert_ne!(
        recomputed.generation, first.generation,
        "после сброса ответ считается заново"
    );
    assert_eq!(
        recomputed.report.previous.unwrap().origin,
        PreviousFrameOrigin::ReadFromDisk
    );
}

#[test]
fn a_frame_without_timing_is_a_named_outcome_and_does_not_become_the_previous_frame() {
    let dir = TestDir::new("motion-no-timing");
    let mut spec = MotionSeriesSpec::with_offsets(&[(0, 0), (4, 0)]);
    spec.readout_skew = None;
    let directory = write_motion_series(dir.path(), "20261130-100500_cam2", &spec);
    let mut tracker = tracker_for(&directory, &test_profile(dir.path()), AfterSeek::default());
    let result = analyze(&mut tracker, &directory, 0);
    assert_eq!(
        result.report.outcome,
        AlignmentOutcome::Unavailable(AlignmentUnavailable::TimingIncomplete(
            camera_motion::TimingError::ReadoutSkewMissing
        ))
    );
    assert_eq!(tracker.remembered_frame(), None);
    assert!(result.planes.is_none());

    let dir_missing = TestDir::new("motion-no-metadata");
    let mut spec = MotionSeriesSpec::with_offsets(&[(0, 0), (4, 0)]);
    spec.frame_without_metadata = Some(1);
    let directory = write_motion_series(dir_missing.path(), "20261130-100600_cam2", &spec);
    let mut tracker = tracker_for(&directory, &test_profile(dir_missing.path()), AfterSeek::default());
    analyze(&mut tracker, &directory, 0);
    let result = analyze(&mut tracker, &directory, 1);
    assert_eq!(
        result.report.outcome,
        AlignmentOutcome::Unavailable(AlignmentUnavailable::TimingIncomplete(
            camera_motion::TimingError::ExposureMissing
        ))
    );
}

#[test]
fn a_camera_missing_from_the_profile_or_no_profile_at_all_is_a_named_outcome_for_every_frame() {
    let dir = TestDir::new("motion-profile");
    let directory = write_motion_series(
        dir.path(),
        "20261130-100700_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0), (4, 0)]),
    );
    // Профиль без камеры серии.
    let other_camera = dir.path().join("other-camera.json");
    std::fs::write(
        &other_camera,
        super::motion_series::TEST_PROFILE_JSON.replace("\"camera\": \"2\"", "\"camera\": \"9\""),
    )
    .unwrap();
    let profile = super::setup::load_motion_profile(&other_camera);
    let mut tracker = tracker_for(&directory, &profile, AfterSeek::default());
    for index in 0..2 {
        assert_eq!(
            analyze(&mut tracker, &directory, index).report.outcome,
            AlignmentOutcome::Unavailable(AlignmentUnavailable::CameraNotInProfile("2".to_owned())),
            "кадр {index}"
        );
    }
    // Профиля нет вовсе: причина называет путь.
    let missing = super::setup::load_motion_profile(&dir.path().join("no-such.json"));
    let mut tracker = tracker_for(&directory, &missing, AfterSeek::default());
    match analyze(&mut tracker, &directory, 0).report.outcome {
        AlignmentOutcome::Unavailable(AlignmentUnavailable::ProfileNotLoaded(text)) => {
            assert!(text.contains("no-such.json"), "{text}");
        }
        other => panic!("{other:?}"),
    }
    // Профиль устройства из репозитория разбирается тем же кодом, что у окна, и знает камеры телефона.
    let repository = super::motion_series::repository_profile().expect("профиль репозитория читается");
    for camera in ["1", "2", "3"] {
        assert!(
            repository.camera(camera).is_some(),
            "камеры {camera} нет в профиле репозитория"
        );
    }
}

#[test]
fn the_previous_frame_is_taken_from_the_same_named_region_as_the_current_one() {
    let dir = TestDir::new("motion-regions");
    let mut spec = MotionSeriesSpec::with_offsets(&[(0, 0), (4, 0), (8, 0)]);
    // Первая область по порядку — маленькая вырезка; нужная («full») — вторая.
    spec.crop_before_full = true;
    let directory = write_motion_series(dir.path(), "20261130-100800_cam2", &spec);
    let mut tracker = tracker_for(&directory, &test_profile(dir.path()), AfterSeek::default());
    // Кадр 2 без памяти: прошлый (кадр 1) читается с диска.
    let result = analyze(&mut tracker, &directory, 2);
    let previous = result.report.previous.expect("прошлый кадр прочитан");
    assert_eq!(previous.origin, PreviousFrameOrigin::ReadFromDisk);
    assert!((measured(&result).final_center_shift.dx - 4.0).abs() < SHIFT_TOLERANCE_PX);

    // Области с таким именем в прошлом кадре нет: исход называет имя, а не берёт чужую область.
    let mut reader = SeriesReader::open(&directory).unwrap();
    let recorded = reader.read_frame(FrameIndex(1)).unwrap();
    let mut renamed = recorded.region("full").unwrap().clone();
    renamed.name = "нет-такой".to_owned();
    let mut fresh = tracker_for(&directory, &test_profile(dir.path()), AfterSeek::default());
    let missing = fresh.analyze(&CurrentFrame {
        index: 1,
        passport: &recorded.passport,
        region: &renamed,
        gap_before: None,
    });
    match missing.report.outcome {
        AlignmentOutcome::Unavailable(AlignmentUnavailable::PreviousFrameUnreadable(text)) => {
            assert!(text.contains("нет-такой"), "{text}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_temporary_failure_is_not_cached_for_the_same_frame() {
    let dir = TestDir::new("motion-no-cache");
    let directory = write_motion_series(
        dir.path(),
        "20261130-100900_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0), (4, 0)]),
    );
    // Файл гироскопа испорчен: чтение гироскопа — временный сбой, а не свойство кадра.
    std::fs::write(directory.join("gyro.jsonl"), "это не json\n").unwrap();
    let mut tracker = tracker_for(&directory, &test_profile(dir.path()), AfterSeek::default());
    analyze(&mut tracker, &directory, 0);
    let first = analyze(&mut tracker, &directory, 1);
    assert!(first.report.gyro_problem.is_some(), "{:?}", first.report);
    let again = analyze(&mut tracker, &directory, 1);
    assert_ne!(first.generation, again.generation, "сбой не должен залипнуть в кэше");
}

#[test]
fn a_large_clock_offset_in_the_profile_still_gets_gyro_samples_around_the_shifted_moments() {
    // Поправка часов 60 мс: моменты кадров в шкале гироскопа сдвинуты на 60 мс вперёд. Запас чтения 20 мс без
    // поправки не накрыл бы их — гироскоп «без показаний», и ответ был бы только по картинке.
    let dir = TestDir::new("motion-clock-offset");
    let directory = write_motion_series(
        dir.path(),
        "20261130-100900_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0), (6, 2)]),
    );
    let path = dir.path().join("camera-motion-offset.json");
    let json =
        super::motion_series::TEST_PROFILE_JSON.replace("\"clock_offset_ns\": 0", "\"clock_offset_ns\": 60000000");
    assert_ne!(json, super::motion_series::TEST_PROFILE_JSON, "поправка подставлена");
    std::fs::write(&path, json).unwrap();
    let profile = super::setup::load_motion_profile(&path);
    let mut tracker = tracker_for(&directory, &profile, AfterSeek::default());
    analyze(&mut tracker, &directory, 0);
    let result = analyze(&mut tracker, &directory, 1);
    assert_eq!(result.report.gyro_problem, None);
    let numbers = measured(&result);
    assert_eq!(
        numbers.provenance,
        MotionProvenance::GyroRefinedByImage,
        "гироскоп участвовал в ответе"
    );
    assert!(numbers.gyro_center_shift.is_some());
}
