//! Тесты подготовки вида «Совмещение»: геометрия камеры серии из профиля и время кадра из паспорта.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение"
)]

use camera_motion::{OpticalStabilization, StreamEpoch};
use raw_series::events::FrameIndex;
use raw_series::reader::SeriesReader;

use super::SeriesMotion;
use crate::engine::alignment::motion_series::{self, MotionSeriesSpec, test_profile, write_motion_series};
use crate::engine::alignment_api::AlignmentUnavailable;
use crate::frame_params::ShadingPolicy;
use crate::test_series::TestDir;

#[test]
fn geometry_comes_from_the_profile_in_buffer_pixels_and_the_stamp_from_the_passport() {
    let dir = TestDir::new("setup-geometry");
    let directory = write_motion_series(
        dir.path(),
        "20261130-110000_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0)]),
    );
    let mut reader = SeriesReader::open(&directory).unwrap();
    let motion = SeriesMotion::build(
        &test_profile(dir.path()),
        reader.manifest(),
        ShadingPolicy::AsProduct,
        StreamEpoch(7),
    )
    .unwrap();
    let geometry = motion.estimator().geometry();
    // Сенсорная область равна буферу: числа профиля переходят в пиксели буфера без масштаба.
    assert_eq!(geometry.focal_px(), 1200.0);
    assert_eq!(
        (geometry.principal_point().x, geometry.principal_point().y),
        (768.0, 576.0)
    );
    assert_eq!(geometry.stabilization(), OpticalStabilization::Absent);
    assert_eq!(
        motion.image_config().levels,
        camera_motion::MotionConfig::default().image.levels
    );

    let recorded = reader.read_frame(FrameIndex(0)).unwrap();
    let stamp = motion.stamp_of(&recorded.passport).unwrap();
    assert_eq!(stamp.stream.epoch, StreamEpoch(7));
    assert_eq!(stamp.stream.camera.to_string(), "2");
    assert_eq!(stamp.timing.rows(), motion_series::HEIGHT);
    assert_eq!(stamp.timing.exposure().as_millis(), 8);
    assert_eq!(stamp.timing.readout_skew().as_millis(), 10);
    assert_eq!(stamp.timing.exposure_start(), recorded.passport.sensor_timestamp);
}

#[test]
fn a_crop_series_is_refused_with_a_reason_before_any_geometry_is_built() {
    let dir = TestDir::new("setup-crop");
    let directory = write_motion_series(
        dir.path(),
        "20261130-110100_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0)]),
    );
    let reader = SeriesReader::open(&directory).unwrap();
    let result = SeriesMotion::build(
        &test_profile(dir.path()),
        reader.manifest(),
        ShadingPolicy::OffForCrop,
        StreamEpoch(1),
    );
    match result {
        Err(AlignmentUnavailable::UnsupportedLayout(text)) => assert!(text.contains("вырезк"), "{text}"),
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("вырезку совмещать нельзя"),
    }
}

/// Манифест серии, где полезная область начинается с `(left, top)` и на столько же короче с обеих сторон.
fn manifest_with_valid_area(
    manifest: &raw_series::manifest::SeriesManifest,
    left: u32,
    top: u32,
) -> raw_series::manifest::SeriesManifest {
    use camera_contract::geometry::{PixelRect, PixelSize};
    use camera_contract::lens_shading::ValidAreaOnSensor;
    let mut shifted = manifest.clone();
    let buffer = shifted.stream.buffer_size;
    let size = PixelSize::new(buffer.width - 2 * left, buffer.height - 2 * top);
    shifted.stream.valid_area = PixelRect { left, top, size };
    // Активная область = полезная (масштаб 1): ось профиля отсчитывается от её угла.
    shifted.stream.sensor_area = ValidAreaOnSensor::whole_active_array(size);
    shifted
}

#[test]
fn a_valid_area_away_from_the_buffer_corner_is_measured_in_buffer_pixels_not_refused() {
    let dir = TestDir::new("setup-offset");
    let directory = write_motion_series(
        dir.path(),
        "20261130-110200_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0)]),
    );
    let mut reader = SeriesReader::open(&directory).unwrap();
    let manifest = manifest_with_valid_area(reader.manifest(), 16, 8);
    let motion = SeriesMotion::build(
        &test_profile(dir.path()),
        &manifest,
        ShadingPolicy::AsProduct,
        StreamEpoch(1),
    )
    .expect("полезная область со смещением годится");
    // Ось профиля (768, 576) — в пикселях активной области; в буфере она сдвинута на начало области.
    let axis = motion.estimator().geometry().principal_point();
    assert_eq!((axis.x, axis.y), (784.0, 584.0));

    let recorded = reader.read_frame(FrameIndex(0)).unwrap();
    let region = recorded.region("full").unwrap();
    let samples = noise_calibration::raw10::unpack_region(region).unwrap();
    let black = motion.frame_black_level(&recorded.passport);
    let view = motion.mosaic_view(&samples, region.rect, black).unwrap();
    assert_eq!((view.origin.left, view.origin.top), (16, 8));
    assert_eq!(
        (view.width, view.height),
        (motion_series::WIDTH - 32, motion_series::HEIGHT - 16)
    );
    let pyramid = camera_motion::image_align::LumaPyramid::from_mosaic(view, motion.image_config()).unwrap();
    let base = pyramid.level(0).unwrap();
    assert_eq!((base.origin_in_buffer.x, base.origin_in_buffer.y), (16.0, 8.0));
    // Первый пиксель уровня 0 — квадрат 2×2 буфера в (16, 8), а не в углу буфера.
    let width = region.rect.size.width as usize;
    let at = |x: usize, y: usize| f32::from(samples[y * width + x]);
    let expected = at(16, 8) + at(17, 8) + at(16, 9) + at(17, 9) - black.iter().sum::<f32>();
    assert!(
        (base.pixels[0] - expected).abs() < 1e-3,
        "{} против {expected}",
        base.pixels[0]
    );
    assert_eq!(
        motion.stamp_of(&recorded.passport).unwrap().timing.rows(),
        motion_series::HEIGHT - 16
    );
}

#[test]
fn an_odd_start_of_the_valid_area_is_refused_because_the_two_by_two_square_would_shift() {
    let dir = TestDir::new("setup-odd");
    let directory = write_motion_series(
        dir.path(),
        "20261130-110300_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0)]),
    );
    let reader = SeriesReader::open(&directory).unwrap();
    let manifest = manifest_with_valid_area(reader.manifest(), 3, 2);
    match SeriesMotion::build(
        &test_profile(dir.path()),
        &manifest,
        ShadingPolicy::AsProduct,
        StreamEpoch(1),
    ) {
        Err(AlignmentUnavailable::UnsupportedLayout(text)) => assert!(text.contains("2×2"), "{text}"),
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("нечётное начало сдвинуло бы квадрат мозаики"),
    }
}

#[test]
fn the_frame_black_level_is_the_dynamic_one_when_the_passport_has_it() {
    let dir = TestDir::new("setup-black");
    let directory = write_motion_series(
        dir.path(),
        "20261130-110400_cam2",
        &MotionSeriesSpec::with_offsets(&[(0, 0)]),
    );
    let mut reader = SeriesReader::open(&directory).unwrap();
    let motion = SeriesMotion::build(
        &test_profile(dir.path()),
        reader.manifest(),
        ShadingPolicy::AsProduct,
        StreamEpoch(1),
    )
    .unwrap();
    let mut passport = reader.read_frame(FrameIndex(0)).unwrap().passport;
    // В тестовой серии динамического чёрного нет: берётся статический паспорта потока.
    assert_eq!(motion.frame_black_level(&passport), [64.0; 4]);
    if let camera_contract::frame_passport::FrameCaptureMeta::Paired(details) = &mut passport.capture {
        details.color.dynamic_black_level = Some([66.0, 65.0, 67.0, 64.5]);
    } else {
        panic!("у кадра 0 есть метаданные");
    }
    assert_eq!(motion.frame_black_level(&passport), [66.0, 65.0, 67.0, 64.5]);
}
