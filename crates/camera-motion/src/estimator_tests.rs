//! Сводящий модуль: правило «гироскоп + картинка» и различимые исходы на синтетике.
//!
//! Кадры — настоящая мозаика BGGR через `image_align::test_scene` (тот же путь `from_mosaic`, что у
//! продукта), гироскоп — показания 400 Гц через `gyro::test_support`.

use camera_contract::ids::CameraId;
use shell_contract::motion::GyroSample;

use super::*;
use crate::answer::{GyroUnavailable, ImageFailure};
use crate::config::ImageAlignConfig;
use crate::geometry::CameraGeometrySpec;
use crate::gyro::test_support::{MS, frame, identity_axes, samples_400hz};
use crate::image_align::MosaicOrigin;
use crate::image_align::test_scene::{Capture, Scene, pyramid_with_config, render_mosaic};
use crate::timing::{FrameTiming, FrameTimingParts, StreamEpoch, StreamKey};
use crate::units::{BufferPoint, ClockOffset, PixelDistance};

/// Размер синтетического кадра (мозаика): мельче настоящего, чтобы тесты шли быстро.
const WIDTH: u32 = 1024;
const HEIGHT: u32 = 768;
/// Фокус синтетической камеры, пиксели буфера.
const FOCAL_PX: f64 = 1000.0;
/// Опорный кадр начинается в 1 с, цель — через кадр 60 к/с.
const REFERENCE_START: i64 = 1_000 * MS;
const FRAME_INTERVAL: i64 = 16_666_667;

fn stream(epoch: u64) -> StreamKey {
    StreamKey {
        camera: CameraId::new("2").expect("ID камеры"),
        epoch: StreamEpoch(epoch),
    }
}

fn stamp(start: i64, epoch: u64) -> FrameStamp {
    let timing = FrameTiming::new(FrameTimingParts {
        rows: HEIGHT,
        ..frame(start, 8, 10).into()
    })
    .expect("время кадра теста");
    FrameStamp {
        stream: stream(epoch),
        timing,
    }
}

fn geometry(stabilization: OpticalStabilization) -> CameraGeometry {
    // Оси устройства = оси камеры: знак проверяется в тестах gyro, здесь — только правило сведения.
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: FOCAL_PX,
        principal_point: BufferPoint::new(f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0),
        gyro_axes: identity_axes(),
        stabilization,
        clock_offset: ClockOffset::ZERO,
    })
    .expect("геометрия теста")
}

/// Настройки под маленький кадр: 4 уровня, сетка 4×3, без грубой «половины» уровня 0.
fn config() -> MotionConfig {
    let defaults = MotionConfig::default();
    MotionConfig {
        image: ImageAlignConfig {
            levels: 4,
            finest_level: 0,
            tile_columns: 4,
            tile_rows: 3,
            ..defaults.image
        },
        ..defaults
    }
}

/// Гироскоп с постоянной скоростью вокруг оси y камеры, покрывающий оба кадра с запасом.
fn steady_yaw(rad_per_s: f64) -> Vec<GyroSample> {
    samples_400hz(
        REFERENCE_START - 50 * MS,
        REFERENCE_START + FRAME_INTERVAL + 80 * MS,
        |_| [0.0, rad_per_s, 0.0],
    )
}

/// Пирамиды двух кадров: цель видит сцену, сдвинутую на `(dx, dy)` пикселей буфера.
fn image_pair(dx: f64, dy: f64) -> (LumaPyramid, LumaPyramid) {
    let scene = Scene::textured();
    let capture = Capture::clean(WIDTH, HEIGHT);
    let reference = render_mosaic(&capture, &scene, &|x, y| (x, y));
    let target = render_mosaic(&capture, &scene, &|x, y| (x + dx, y + dy));
    (pyramid(&reference, &capture), pyramid(&target, &capture))
}

/// Пирамида под настройки оценщика этих тестов.
fn pyramid(samples: &[u16], capture: &Capture) -> LumaPyramid {
    pyramid_with_config(samples, capture, &config().image, MosaicOrigin::BUFFER_CORNER)
}

/// Оценщик с настройками этих тестов.
fn estimator(stabilization: OpticalStabilization) -> MotionEstimator {
    MotionEstimator::new(config(), geometry(stabilization)).expect("настройки теста годны")
}

fn flat_pair() -> (LumaPyramid, LumaPyramid) {
    let capture = Capture::clean(WIDTH, HEIGHT);
    let flat = vec![300u16; (WIDTH * HEIGHT) as usize];
    (pyramid(&flat, &capture), pyramid(&flat, &capture))
}

fn center() -> BufferPoint {
    BufferPoint::new(f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0)
}

fn ready(answer: MotionAnswer) -> FrameMotion {
    match answer {
        MotionAnswer::Ready(motion) => motion,
        MotionAnswer::Unavailable(reason) => panic!("ждали ответ, получили {reason:?}"),
    }
}

#[test]
fn stabilized_camera_trusts_the_image_over_a_gyro_that_saw_the_hand() {
    // Гироскоп: 0,3 рад/с → за кадр ≈ 5 мрад → ≈ 5 px сдвига у середины. Стабилизация сдвигает
    // ЛИНЗУ: она гасит сдвиг картинки, но перспектива поворота (по краям кадра больше, чем в центре)
    // остаётся. Поэтому настоящее движение = поворот гироскопа, затем ровный сдвиг линзы, который
    // оставляет у середины только 0,5 px. Ответ обязан быть этим движением, а не гироскопом.
    let estimator = estimator(OpticalStabilization::ActiveUnreported);
    let gyro = steady_yaw(0.3);
    let reference = stamp(REFERENCE_START, 1);
    let target = stamp(REFERENCE_START + FRAME_INTERVAL, 1);
    let gyro_only = ready(estimator.between(&reference, &target, &gyro, None));
    let (gyro_dx, _) = gyro_only.transform.displacement_at(center());
    assert!(
        gyro_dx.abs() > 4.0,
        "гироскоп сам по себе предсказывает ≈ 5 px, а не {gyro_dx}"
    );

    let lens_shift = TargetToReference::translation(0.5 - gyro_dx, 0.0);
    let truth = gyro_only.transform.then(&lens_shift);
    let scene = Scene::textured();
    let capture = Capture::clean(WIDTH, HEIGHT);
    let reference_mosaic = render_mosaic(&capture, &scene, &|x, y| (x, y));
    let target_mosaic = render_mosaic(&capture, &scene, &|x, y| {
        let seen = truth.map(BufferPoint::new(x, y));
        (seen.x, seen.y)
    });
    let (reference_image, target_image) = (pyramid(&reference_mosaic, &capture), pyramid(&target_mosaic, &capture));
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    let motion = ready(estimator.between(&reference, &target, &gyro, Some(images)));

    let (dx, dy) = motion.transform.displacement_at(center());
    assert!(
        (dx - 0.5).abs() < 0.05 && dy.abs() < 0.05,
        "у середины — картинка (0,5; 0), а не гироскоп: ({dx}, {dy})"
    );
    // Углы кадра (внутри крайних плиток) тоже совпадают с настоящим движением, с перспективой.
    for corner in [BufferPoint::new(100.0, 100.0), BufferPoint::new(924.0, 668.0)] {
        let error = motion.transform.map(corner).distance_to(truth.map(corner));
        assert!(error.pixels() < 0.1, "угол {corner:?}: ошибка {error:?}");
    }
    assert_eq!(motion.provenance, MotionProvenance::GyroRefinedByImage);
    let ImageCheck::Confirmed(evidence) = motion.image else {
        panic!("картинка должна подтвердить ответ: {:?}", motion.image);
    };
    assert_eq!(evidence.total_tiles, 12);
    assert!(
        motion.expected_error.pixels() < 0.1,
        "ошибка по остатку картинки: {:?}",
        motion.expected_error
    );
}

#[test]
fn gyro_only_answer_carries_a_larger_error_when_stabilization_hides_the_lens() {
    let gyro = steady_yaw(0.05);
    let limits = MotionConfig::default().limits;
    let without = estimator(OpticalStabilization::Absent);
    let with = estimator(OpticalStabilization::ActiveUnreported);
    let reference = stamp(REFERENCE_START, 1);
    let target = stamp(REFERENCE_START + FRAME_INTERVAL, 1);

    let plain = ready(without.between(&reference, &target, &gyro, None));
    let stabilized = ready(with.between(&reference, &target, &gyro, None));
    assert_eq!(plain.provenance, MotionProvenance::Gyro);
    // Ошибка = пол + доля предсказанного сдвига у оси (≈ 0,83 px при 0,05 рад/с за кадр).
    let (dx, dy) = plain.transform.displacement_at(center());
    let predicted = PixelDistance(dx.hypot(dy));
    assert!(
        predicted.pixels() > 0.5,
        "гироскоп предсказывает заметный сдвиг: {predicted:?}"
    );
    assert_eq!(
        plain.expected_error,
        limits.gyro_only_without_stabilization.for_predicted_shift(predicted)
    );
    assert_eq!(
        stabilized.expected_error,
        limits.gyro_only_with_stabilization.for_predicted_shift(predicted)
    );
    // Без движения ошибка — только пол.
    let still = ready(without.between(&reference, &target, &steady_yaw(0.0), None));
    assert!((still.expected_error.pixels() - limits.gyro_only_without_stabilization.floor_px).abs() < 1e-9);
    assert!(stabilized.expected_error > plain.expected_error);
    // Перенос один и тот же: стабилизация меняет доверие, а не сам ответ гироскопа.
    assert_eq!(plain.transform, stabilized.transform);
    assert_eq!(plain.image, ImageCheck::NotProvided);
    assert_eq!(plain.gyro_disagreement, None);
}

#[test]
fn missing_gyro_falls_back_to_the_image_alone() {
    let estimator = estimator(OpticalStabilization::Absent);
    let (reference_image, target_image) = image_pair(-2.25, 1.5);
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    let motion = ready(estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &[],
        Some(images),
    ));
    assert_eq!(motion.provenance, MotionProvenance::ImageOnly);
    let (dx, dy) = motion.transform.displacement_at(center());
    assert!((dx + 2.25).abs() < 0.05 && (dy - 1.5).abs() < 0.05, "({dx}, {dy})");
}

#[test]
fn no_gyro_and_no_image_is_a_named_outcome_not_zero_motion() {
    let estimator = estimator(OpticalStabilization::Absent);
    let answer = estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &[],
        None,
    );
    assert_eq!(
        answer,
        MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
            gyro: GyroUnavailable::NoSamples,
            image: ImageVerdict::NotProvided
        })
    );
}

#[test]
fn gyro_gap_and_featureless_image_report_both_reasons() {
    let estimator = estimator(OpticalStabilization::Absent);
    // Дыра 30 мс посреди интервала кадров.
    let gyro: Vec<_> = steady_yaw(0.01)
        .into_iter()
        .filter(|sample| {
            let time = sample.time.as_nanos();
            !(REFERENCE_START..REFERENCE_START + 30 * MS).contains(&time)
        })
        .collect();
    let (reference_image, target_image) = flat_pair();
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    let answer = estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &gyro,
        Some(images),
    );
    match answer {
        MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
            gyro: GyroUnavailable::Gap { .. },
            image: ImageVerdict::Unreliable(ImageFailure::TooFewInliers { .. }),
        }) => {}
        other => panic!("ждали «дыра + картинка без фактуры», получили {other:?}"),
    }
}

#[test]
fn frames_of_different_streams_are_never_aligned() {
    let estimator = estimator(OpticalStabilization::Absent);
    let (reference_image, target_image) = image_pair(0.0, 0.0);
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    // Гироскоп и картинка годны, но поток перезапущен: память чужая.
    let answer = estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 2),
        &steady_yaw(0.0),
        Some(images),
    );
    assert_eq!(answer, MotionAnswer::Unavailable(NoMotionReason::DifferentStream));
}

#[test]
fn target_not_after_reference_is_rejected() {
    let estimator = estimator(OpticalStabilization::Absent);
    let same_time = estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START, 1),
        &steady_yaw(0.0),
        None,
    );
    assert_eq!(
        same_time,
        MotionAnswer::Unavailable(NoMotionReason::TargetNotAfterReference)
    );
    let reversed = estimator.between(
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &stamp(REFERENCE_START, 1),
        &steady_yaw(0.0),
        None,
    );
    assert_eq!(
        reversed,
        MotionAnswer::Unavailable(NoMotionReason::TargetNotAfterReference)
    );
}

#[test]
fn fast_pan_beyond_the_limit_is_too_large_even_with_images() {
    let mut motion_config = config();
    motion_config.limits.max_center_shift_px = 20.0;
    let estimator =
        MotionEstimator::new(motion_config, geometry(OpticalStabilization::Absent)).expect("настройки теста годны");
    // 2 рад/с → ≈ 33 px за кадр у середины: больше предела 20 px.
    let (reference_image, target_image) = image_pair(0.0, 0.0);
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    let answer = estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &steady_yaw(2.0),
        Some(images),
    );
    match answer {
        MotionAnswer::Unavailable(NoMotionReason::TooLarge { center_shift }) => {
            assert!(
                center_shift.pixels() > 30.0 && center_shift.pixels() < 36.0,
                "{center_shift:?}"
            );
        }
        other => panic!("ждали «слишком велико», получили {other:?}"),
    }
}

#[test]
fn rejected_image_is_named_in_a_gyro_answer() {
    let estimator = estimator(OpticalStabilization::Absent);
    let (reference_image, target_image) = flat_pair();
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    let motion = ready(estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &steady_yaw(0.05),
        Some(images),
    ));
    assert_eq!(motion.provenance, MotionProvenance::Gyro);
    assert!(
        matches!(motion.image, ImageCheck::Rejected(ImageFailure::TooFewInliers { .. })),
        "причина отказа картинки не теряется: {:?}",
        motion.image
    );
}

#[test]
fn gyro_gap_with_a_good_image_answers_from_the_image() {
    let estimator = estimator(OpticalStabilization::Absent);
    let gyro: Vec<_> = steady_yaw(0.01)
        .into_iter()
        .filter(|sample| !(REFERENCE_START..REFERENCE_START + 30 * MS).contains(&sample.time.as_nanos()))
        .collect();
    let (reference_image, target_image) = image_pair(1.25, -0.75);
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    let motion = ready(estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &gyro,
        Some(images),
    ));
    assert_eq!(motion.provenance, MotionProvenance::ImageOnly);
    assert_eq!(motion.gyro_disagreement, None);
    let (dx, dy) = motion.transform.displacement_at(center());
    assert!((dx - 1.25).abs() < 0.05 && (dy + 0.75).abs() < 0.05, "({dx}, {dy})");
}

#[test]
fn image_shift_beyond_the_limit_is_too_large_without_gyro() {
    let mut motion_config = config();
    motion_config.limits.max_center_shift_px = 3.0;
    let estimator =
        MotionEstimator::new(motion_config, geometry(OpticalStabilization::Absent)).expect("настройки теста годны");
    let (reference_image, target_image) = image_pair(6.0, 0.0);
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    let answer = estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &[],
        Some(images),
    );
    match answer {
        MotionAnswer::Unavailable(NoMotionReason::TooLarge { center_shift }) => {
            assert!((center_shift.pixels() - 6.0).abs() < 0.1, "{center_shift:?}");
        }
        other => panic!("ждали «слишком велико» по картинке, получили {other:?}"),
    }
}

#[test]
fn refined_answer_reports_how_far_the_gyro_was_off_at_the_axis() {
    // Без стабилизации гироскоп ≈ −0,8 px (0,05 рад/с), картинка — ровно 0: расхождение ≈ 0,8 px.
    let estimator = estimator(OpticalStabilization::Absent);
    let gyro = steady_yaw(0.05);
    let reference = stamp(REFERENCE_START, 1);
    let target = stamp(REFERENCE_START + FRAME_INTERVAL, 1);
    let gyro_shift = ready(estimator.between(&reference, &target, &gyro, None))
        .transform
        .displacement_at(center());
    let (reference_image, target_image) = image_pair(0.0, 0.0);
    let images = ImagePair {
        reference: &reference_image,
        target: &target_image,
    };
    let motion = ready(estimator.between(&reference, &target, &gyro, Some(images)));
    let disagreement = motion.gyro_disagreement.expect("расхождение с гироскопом");
    let expected = gyro_shift.0.hypot(gyro_shift.1);
    assert!(
        expected > 0.5,
        "гироскоп должен заметно предсказывать движение: {expected}"
    );
    assert!(
        (disagreement.pixels() - expected).abs() < 0.05,
        "{disagreement:?} против {expected}"
    );
}

#[test]
fn transform_with_nan_counts_as_too_large_not_as_ready() {
    let estimator = estimator(OpticalStabilization::Absent);
    let poisoned = TargetToReference::translation(f64::NAN, 0.0);
    assert!(matches!(
        estimator.too_large(&poisoned),
        Some(MotionAnswer::Unavailable(NoMotionReason::TooLarge { .. }))
    ));
    assert_eq!(estimator.too_large(&TargetToReference::IDENTITY), None);
}

#[test]
fn invalid_settings_are_refused_at_construction() {
    let mut broken = config();
    broken.image.max_iterations_per_level = 0;
    assert_eq!(
        MotionEstimator::new(broken, geometry(OpticalStabilization::Absent)),
        Err(MotionConfigError::Image(
            crate::config_validation::ImageAlignConfigError::NoIterations
        ))
    );
}

/// Опорный кадр — сплошной пересвет (белый 1023 во всех отсчётах), цель — сцена с фактурой.
fn clipped_reference_pair() -> (LumaPyramid, LumaPyramid) {
    let scene = Scene::textured();
    let capture = Capture::clean(WIDTH, HEIGHT);
    let clipped = vec![1023_u16; (WIDTH * HEIGHT) as usize];
    let textured = render_mosaic(&capture, &scene, &|x, y| (x, y));
    (pyramid(&clipped, &capture), pyramid(&textured, &capture))
}

#[test]
fn clipped_reference_never_confirms_motion_and_is_not_zero_motion_without_gyro() {
    let (reference, target) = clipped_reference_pair();
    let images = Some(ImagePair {
        reference: &reference,
        target: &target,
    });
    let estimator = estimator(OpticalStabilization::Absent);

    // Без гироскопа: «нет данных», а не «картинка подтвердила, движения нет».
    let alone = estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &[],
        images,
    );
    assert!(
        matches!(
            alone,
            MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
                gyro: GyroUnavailable::NoSamples,
                image: ImageVerdict::Unreliable(ImageFailure::TooFewInliers { inliers: 0, .. }),
            })
        ),
        "{alone:?}"
    );

    // С гироскопом: ответ гироскопа, картинка названа отвергнутой, а не подтвердившей.
    let with_gyro = ready(estimator.between(
        &stamp(REFERENCE_START, 1),
        &stamp(REFERENCE_START + FRAME_INTERVAL, 1),
        &steady_yaw(0.2),
        images,
    ));
    assert_eq!(with_gyro.provenance, MotionProvenance::Gyro);
    assert!(
        matches!(
            with_gyro.image,
            ImageCheck::Rejected(ImageFailure::TooFewInliers { .. })
        ),
        "{:?}",
        with_gyro.image
    );
}

#[test]
fn align_to_reference_with_seed_refines_shift_and_never_echoes_unconfirmed_seed() {
    let est = estimator(OpticalStabilization::ActiveUnreported);
    let reference_stamp = stamp(REFERENCE_START, 1);
    let target_stamp = stamp(REFERENCE_START + FRAME_INTERVAL * 30, 1);
    // Сдвиг 18 px (далеко от тождества, но подсказка рядом — 17,5 px): картинка точно сходится.
    let (reference_image, target_image) = image_pair(18.0, -4.0);
    let seed = TargetToReference::translation(17.5, -3.5);
    let ready_motion = ready(est.align_to_reference_with_seed(
        &reference_stamp,
        &target_stamp,
        &seed,
        ImagePair {
            reference: &reference_image,
            target: &target_image,
        },
    ));
    assert_eq!(ready_motion.provenance, MotionProvenance::ImageOnly);
    assert_eq!(ready_motion.gyro_disagreement, None);
    let (dx, dy) = ready_motion.transform.displacement_at(center());
    assert!((dx - 18.0).abs() < 0.15 && (dy - (-4.0)).abs() < 0.15, "({dx}, {dy})");

    // Чужой поток — отказ, не подстановка seed.
    let other_stream = stamp(REFERENCE_START + FRAME_INTERVAL * 30, 2);
    assert_eq!(
        est.align_to_reference_with_seed(
            &reference_stamp,
            &other_stream,
            &seed,
            ImagePair {
                reference: &reference_image,
                target: &target_image,
            },
        ),
        MotionAnswer::Unavailable(NoMotionReason::DifferentStream)
    );

    // Сдвиг больше предела — `TooLarge`.
    let huge_seed = TargetToReference::translation(1000.0, 0.0);
    assert!(matches!(
        est.align_to_reference_with_seed(
            &reference_stamp,
            &target_stamp,
            &huge_seed,
            ImagePair {
                reference: &reference_image,
                target: &target_image,
            },
        ),
        MotionAnswer::Unavailable(NoMotionReason::TooLarge { .. })
    ));

    // Пересвеченный опорный кадр: картинка не сходится → честный отказ, seed НЕ возвращается.
    let (clipped_ref, textured_target) = clipped_reference_pair();
    let failed = est.align_to_reference_with_seed(
        &reference_stamp,
        &target_stamp,
        &seed,
        ImagePair {
            reference: &clipped_ref,
            target: &textured_target,
        },
    );
    assert!(
        matches!(
            failed,
            MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
                gyro: GyroUnavailable::NoSamples,
                image: ImageVerdict::Unreliable(ImageFailure::TooFewInliers { .. }),
            })
        ),
        "{failed:?}"
    );
}

fn stamp_with_exposure(start: i64, exposure_ms: u64, epoch: u64) -> FrameStamp {
    let timing = FrameTiming::new(FrameTimingParts {
        rows: HEIGHT,
        ..frame(start, exposure_ms, 10).into()
    })
    .expect("время кадра теста");
    FrameStamp {
        stream: stream(epoch),
        timing,
    }
}

#[test]
fn exposure_blur_limit_rejects_smeared_pan_but_accepts_short_daylight_exposure_and_anchor_gap() {
    let mut motion_config = config();
    motion_config.limits.max_center_shift_px = 256.0;
    motion_config.limits.max_exposure_blur_px = 20.0;
    let est = MotionEstimator::new(motion_config, geometry(OpticalStabilization::Absent)).expect("настройки годны");

    // Панорама 2.4 рад/с: между кадрами 16.67 мс сдвиг ~40 px (< 256 px),
    // при выдержке 16 мс смаз за выдержку ~38.4 px > 20 px -> ExcessiveMotionBlur.
    let gyro = steady_yaw(2.4);
    let ref_long = stamp_with_exposure(REFERENCE_START, 16, 1);
    let tgt_long = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL, 16, 1);
    match est.between(&ref_long, &tgt_long, &gyro, None) {
        MotionAnswer::Unavailable(NoMotionReason::ExcessiveMotionBlur { blur_px }) => {
            assert!(blur_px.pixels() > 35.0 && blur_px.pixels() < 42.0, "{blur_px:?}");
        }
        other => panic!("ждали ExcessiveMotionBlur при длинной выдержке, получили {other:?}"),
    }

    // Та же панорама 2.4 рад/с (~40 px между кадрами), но дневная выдержка 1 мс -> смаз ~2.4 px -> Ready.
    let ref_short = stamp_with_exposure(REFERENCE_START, 1, 1);
    let tgt_short = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL, 1, 1);
    let sharp = ready(est.between(&ref_short, &tgt_short, &gyro, None));
    assert!(sharp.transform.displacement_at(center()).0.abs() > 35.0);

    // Прямое совмещение с кадровым якорем через 30 кадров (~500 мс), сдвиг 18 px (при выдержке 16 мс
    // смаз за кадр всего ~0.58 px): не должен ложно отсекаться как смаз.
    let (ref_img, tgt_img) = image_pair(18.0, 0.0);
    let anchor_ref = stamp_with_exposure(REFERENCE_START, 16, 1);
    let anchor_tgt = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL * 30, 16, 1);
    let anchor_motion = ready(est.align_to_reference_with_seed(
        &anchor_ref,
        &anchor_tgt,
        &TargetToReference::translation(18.0, 0.0),
        ImagePair {
            reference: &ref_img,
            target: &tgt_img,
        },
    ));
    assert!((anchor_motion.transform.displacement_at(center()).0 - 18.0).abs() < 0.15);
}

#[test]
fn prepare_gyro_seed_from_base_composes_step_matches_direct_and_catches_total_too_large() {
    let mut cfg = config();
    cfg.limits.max_center_shift_px = 50.0;
    let est = MotionEstimator::new(cfg, geometry(OpticalStabilization::Absent)).expect("настройки годны");
    let anchor = stamp_with_exposure(REFERENCE_START, 2, 1);
    let mid = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL, 2, 1);
    let next = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL * 2, 2, 1);
    let gyro = samples_400hz(REFERENCE_START - 40 * MS, REFERENCE_START + FRAME_INTERVAL * 4, |_| {
        [0.0, 1.2, 0.0]
    });
    let base_to_anchor = est
        .prepare_gyro_seed(&anchor, &mid, &gyro)
        .expect("до середины < 50 px")
        .seed();
    let incremental = est
        .prepare_gyro_seed_from_base(&mid, &base_to_anchor, &next, &gyro)
        .expect("суммарно ~40 px");
    let direct = est.prepare_gyro_seed(&anchor, &next, &gyro).expect("прямой отсчёт");
    let (p_inc, p_dir) = (incremental.seed().map(center()), direct.seed().map(center()));
    assert!(
        (p_inc.x - p_dir.x).abs() < 0.02 && (p_inc.y - p_dir.y).abs() < 0.02,
        "{p_inc:?} vs {p_dir:?}"
    );
    let far = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL * 3, 2, 1);
    let next_to_anchor = incremental.seed();
    assert!(matches!(
        est.prepare_gyro_seed_from_base(&next, &next_to_anchor, &far, &gyro),
        Err(MotionAnswer::Unavailable(NoMotionReason::TooLarge { .. }))
    ));
}

#[test]
fn prepare_gyro_seed_from_base_catches_exposure_blur_on_short_step() {
    let mut cfg = config();
    cfg.limits.max_exposure_blur_px = 20.0;
    let est = MotionEstimator::new(cfg, geometry(OpticalStabilization::Absent)).expect("настройки годны");
    let mid = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL, 16, 1);
    let next = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL * 2, 16, 1);
    let gyro = samples_400hz(
        REFERENCE_START - 20 * MS,
        REFERENCE_START + FRAME_INTERVAL * 3 + 40 * MS,
        |_| [0.0, 2.4, 0.0],
    );
    let res = est.prepare_gyro_seed_from_base(&mid, &TargetToReference::translation(5.0, 0.0), &next, &gyro);
    assert!(
        matches!(
            res,
            Err(MotionAnswer::Unavailable(NoMotionReason::ExcessiveMotionBlur { .. }))
        ),
        "{res:?}"
    );
}

#[test]
fn prepare_gyro_seed_from_base_keeps_base_seed_when_gyro_unavailable() {
    let est = estimator(OpticalStabilization::Absent);
    let base = stamp(REFERENCE_START, 1);
    let target = stamp(REFERENCE_START + FRAME_INTERVAL, 1);
    let base_seed = TargetToReference::translation(7.5, -3.25);
    let prepared = est
        .prepare_gyro_seed_from_base(&base, &base_seed, &target, &[])
        .expect("без гироскопа seed сохраняется");
    assert_eq!(prepared.seed(), base_seed);
    assert!(matches!(
        est.resolve_with_prepared_seed(&base, &target, &[], prepared, None),
        MotionAnswer::Unavailable(NoMotionReason::NoEvidence {
            gyro: GyroUnavailable::NoSamples,
            ..
        })
    ));
}

#[test]
fn ois_smooth_pan_with_moderate_gyro_blur_passes_to_image_align_while_extreme_jerk_fails() {
    let mut cfg = config();
    cfg.limits.max_exposure_blur_px = 20.0;
    cfg.limits.ois_max_exposure_blur_px = 80.0;
    let ois_est =
        MotionEstimator::new(cfg.clone(), geometry(OpticalStabilization::ActiveUnreported)).expect("настройки годны");
    let no_ois_est = MotionEstimator::new(cfg, geometry(OpticalStabilization::Absent)).expect("настройки годны");

    // Выдержка 50 мс (1/20 с), плавная панорама 0.5 рад/с -> 25 px по гироскопу (> 20 px, <= 80 px).
    let ref_s = stamp_with_exposure(REFERENCE_START, 50, 1);
    let tgt_s = stamp_with_exposure(REFERENCE_START + FRAME_INTERVAL, 50, 1);
    let smooth_gyro = steady_yaw(0.5);

    // Без OIS отсекается сразу по смазу 25 px > 20 px.
    assert!(matches!(
        no_ois_est.between(&ref_s, &tgt_s, &smooth_gyro, None),
        MotionAnswer::Unavailable(NoMotionReason::ExcessiveMotionBlur { .. })
    ));

    // С OIS пропускается к совмещению по картинке даже при сдвиге-подсказке 35 px за интервал (= 35 px смаза при exp == dt).
    let (ref_img, tgt_img) = image_pair(35.0, 0.0);
    let shift_seed = TargetToReference::translation(35.0, 0.0);
    let shift_ref = stamp_with_exposure(REFERENCE_START, 50, 1);
    let shift_tgt = stamp_with_exposure(REFERENCE_START + 50_000_000, 50, 1);
    assert!(matches!(
        no_ois_est.align_to_reference_with_seed(
            &shift_ref,
            &shift_tgt,
            &shift_seed,
            ImagePair {
                reference: &ref_img,
                target: &tgt_img,
            },
        ),
        MotionAnswer::Unavailable(NoMotionReason::ExcessiveMotionBlur { .. })
    ));
    let ans = ready(ois_est.align_to_reference_with_seed(
        &shift_ref,
        &shift_tgt,
        &shift_seed,
        ImagePair {
            reference: &ref_img,
            target: &tgt_img,
        },
    ));
    assert!((ans.transform.displacement_at(center()).0 - 35.0).abs() < 0.25);
    assert!(matches!(
        ois_est.between(&ref_s, &tgt_s, &smooth_gyro, None),
        MotionAnswer::Ready(_)
    ));

    // Явный рывок 2.5 рад/с за 50 мс -> 125 px > 80 px отсекается даже с OIS.
    let jerk_gyro = steady_yaw(2.5);
    assert!(matches!(
        ois_est.between(&ref_s, &tgt_s, &jerk_gyro, None),
        MotionAnswer::Unavailable(NoMotionReason::ExcessiveMotionBlur { .. })
    ));
}
