//! Тесты предсказания по гироскопу: знаки и порядок поворотов, оси устройства, часы, исходы.

use camera_contract::geometry::SensorOrientation;
use camera_contract::ids::LensFacing;
use shell_contract::motion::GyroSample;

use super::test_support::*;
use super::{GyroMotion, GyroPrediction, predict};
use crate::answer::GyroUnavailable;
use crate::geometry::GyroAxes;
use crate::transform::TargetToReference;
use crate::units::BufferPoint;
use shell_contract::clock::BoottimeNanos;

/// Опорный кадр: центр экспозиции на 5 мс; цель — на 55 мс (интервал 50 мс); перекоса нет.
fn pair_without_skew() -> (crate::timing::FrameTiming, crate::timing::FrameTiming) {
    (frame(0, 10, 0), frame(50 * MS, 10, 0))
}

fn ready(prediction: GyroPrediction) -> GyroMotion {
    match prediction {
        GyroPrediction::Ready(motion) => motion,
        GyroPrediction::Unavailable(reason) => panic!("ждали готовый перенос, получили {reason:?}"),
    }
}

fn constant_rate_samples(velocity: [f64; 3]) -> Vec<GyroSample> {
    samples_400hz(-30 * MS, 120 * MS, |_| velocity)
}

#[test]
fn rotation_about_each_axis_matches_independent_3d_projection() {
    let (reference, target) = pair_without_skew();
    let geometry = geometry_with(identity_axes());
    // Поворот за 50 мс: вокруг x, y, z по отдельности и всеми сразу (крен z — вращение картинки).
    let rates = [[0.5, 0.0, 0.0], [0.0, 0.6, 0.0], [0.0, 0.0, 0.8], [0.4, -0.5, 0.6]];
    for rate in rates {
        let samples = constant_rate_samples(rate);
        let motion = ready(predict(&geometry, &config_with(1), &reference, &target, &samples));
        // Камера 1 (цель) повёрнута относительно камеры 0 (опорной) вектором rate·0.05 с.
        let target_orientation = rodrigues(rate.map(|component| component * 0.05));
        let reference_orientation = rodrigues([0.0; 3]);
        for pixel_in_target in probe_points() {
            // Точка мира на луче цели → её пиксель в опорной камере.
            let world = mul_vec(&target_orientation, pixel_ray(pixel_in_target));
            let expected = project(&reference_orientation, world);
            let mapped = motion.transform.map(pixel_in_target);
            assert!(
                mapped.distance_to(expected).pixels() < 0.01,
                "ось {rate:?}, точка {pixel_in_target:?}: получили {mapped:?}, ждали {expected:?}"
            );
        }
    }
}

#[test]
fn positive_rotation_about_camera_y_puts_the_target_center_to_the_right_in_reference() {
    // Знак «руками»: θ = 0,6 рад/с · 0,05 с = 0,03 рад; ожидание cx + f·tanθ без всякой матрицы.
    let (reference, target) = pair_without_skew();
    let samples = constant_rate_samples([0.0, 0.6, 0.0]);
    let motion = ready(predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &samples,
    ));
    let center = BufferPoint::new(FRAME_COLUMNS / 2.0, f64::from(FRAME_ROWS) / 2.0);
    let mapped = motion.transform.map(center);
    assert!(
        (mapped.x - (center.x + FOCAL_PX * 0.03_f64.tan())).abs() < 1e-3,
        "{mapped:?}"
    );
    assert!((mapped.y - center.y).abs() < 1e-3, "{mapped:?}");
    assert!(
        (motion.rotation_at_center[1] - 0.03).abs() < 1e-6,
        "{:?}",
        motion.rotation_at_center
    );
}

#[test]
fn non_commuting_rotations_compose_in_time_order_in_body_axes() {
    // Сначала 0,5 рад/с вокруг x на 40 мс, потом 0,5 рад/с вокруг y на 40 мс. Тело поворачивается
    // в собственных осях: ΔR = Rx(θ1)·Ry(θ2) (а не Ry·Rx — тот даёт другую точку).
    let (reference, target) = (frame(0, 0, 0), frame(80 * MS, 0, 0));
    let samples = samples_400hz(-30 * MS, 120 * MS, |time| {
        if time < 40 * MS {
            [0.5, 0.0, 0.0]
        } else {
            [0.0, 0.5, 0.0]
        }
    });
    let motion = ready(predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &samples,
    ));
    // Ступенька скорости между показаниями 37,5 и 40 мс — рампа 2,5 мс: каждая ось получает
    // половину рампы (1,25 мс). Углы: x = 0,5·(37,5 + 1,25) мс, y = 0,5·(1,25 + 40) мс.
    let (rx, ry) = (
        rodrigues([0.5 * 0.03875, 0.0, 0.0]),
        rodrigues([0.0, 0.5 * 0.04125, 0.0]),
    );
    let expected_rotation = mul_mat(&rx, &ry);
    let swapped_rotation = mul_mat(&ry, &rx);
    let probe = BufferPoint::new(3500.0, 2800.0);
    let by_rotation = |rotation: &Matrix| {
        let world = mul_vec(rotation, pixel_ray(probe));
        project(&rodrigues([0.0; 3]), world)
    };
    let mapped = motion.transform.map(probe);
    assert!(mapped.distance_to(by_rotation(&expected_rotation)).pixels() < 0.01);
    assert!(
        by_rotation(&expected_rotation)
            .distance_to(by_rotation(&swapped_rotation))
            .pixels()
            > 0.05,
        "тест различает порядок только если порядки дают разные точки"
    );
}

#[test]
fn device_axes_x_shifts_image_along_buffer_x_and_y_against_buffer_y_like_the_wide_measurement() {
    // Замер 04 (ширик): сдвиг картинки ≈ +f·θx по x буфера и ≈ −f·θy по y буфера.
    // Сдвиг картинки — обратный нашему смещению «цель → опорный».
    let (reference, target) = pair_without_skew();
    let geometry = geometry_with(GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back));
    let center = BufferPoint::new(FRAME_COLUMNS / 2.0, f64::from(FRAME_ROWS) / 2.0);
    let angle = 0.6 * 0.05_f64;

    let about_x = ready(predict(
        &geometry,
        &config_with(1),
        &reference,
        &target,
        &constant_rate_samples([0.6, 0.0, 0.0]),
    ));
    let (dx, dy) = about_x.transform.displacement_at(center);
    assert!(
        (-dx - FOCAL_PX * angle.tan()).abs() < 1e-3,
        "сдвиг картинки по x: {}",
        -dx
    );
    assert!(dy.abs() < 1e-3);

    let about_y = ready(predict(
        &geometry,
        &config_with(1),
        &reference,
        &target,
        &constant_rate_samples([0.0, 0.6, 0.0]),
    ));
    let (dx, dy) = about_y.transform.displacement_at(center);
    assert!(dx.abs() < 1e-3);
    assert!(
        (-dy + FOCAL_PX * angle.tan()).abs() < 1e-3,
        "сдвиг картинки по y: {}",
        -dy
    );
}

#[test]
fn clock_offset_shifts_the_interval_by_exactly_the_offset() {
    // Скорость 0 до 50 мс и w после (ступенька). Оба кадра сдвигаются на d (оба в зоне, где
    // ступенька лишь удлиняет «полку» w): угол меняется ровно на w·d.
    let rate = 0.8;
    let samples = samples_400hz(-30 * MS, 200 * MS, |time| {
        if time <= 50 * MS { [0.0; 3] } else { [0.0, rate, 0.0] }
    });
    let (reference, target) = (frame(15 * MS, 10, 0), frame(75 * MS, 10, 0));
    let angle_with_offset = |offset_nanos: i64| {
        let geometry = geometry_with_clock(identity_axes(), crate::units::ClockOffset::from_nanos(offset_nanos));
        ready(predict(&geometry, &config_with(1), &reference, &target, &samples)).rotation_at_center[1]
    };
    let shift_nanos = 1_000_000;
    let difference = angle_with_offset(shift_nanos) - angle_with_offset(0);
    assert!(
        (difference - rate * 1e-3).abs() < 1e-7,
        "ждали {}, получили {difference}",
        rate * 1e-3
    );
    assert!(angle_with_offset(0) > 0.0);
}

#[test]
fn rest_gives_the_identity_transform() {
    let (reference, target) = pair_without_skew();
    let motion = ready(predict(
        &geometry_with(identity_axes()),
        &config_with(8),
        &reference,
        &target,
        &constant_rate_samples([0.0; 3]),
    ));
    for (row, expected_row) in TargetToReference::IDENTITY.matrix.iter().enumerate() {
        for (column, expected) in expected_row.iter().enumerate() {
            assert!(
                (motion.transform.matrix[row][column] - expected).abs() < 1e-9,
                "{:?}",
                motion.transform.matrix
            );
        }
    }
    assert!(motion.rotation_at_center.iter().all(|angle| angle.abs() < 1e-12));
}

#[test]
fn no_samples_is_unavailable_not_identity() {
    let (reference, target) = pair_without_skew();
    let outcome = predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &[],
    );
    assert_eq!(outcome, GyroPrediction::Unavailable(GyroUnavailable::NoSamples));
}

#[test]
fn samples_only_before_the_interval_are_no_samples() {
    // Последнее показание за 100 мс до начала интервала [5 мс, 55 мс]: дальше допуска 10 мс.
    let (reference, target) = pair_without_skew();
    let samples = samples_400hz(-300 * MS, -95 * MS, |_| [0.0, 0.5, 0.0]);
    let outcome = predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &samples,
    );
    assert_eq!(outcome, GyroPrediction::Unavailable(GyroUnavailable::NoSamples));
}

#[test]
fn gap_of_20_ms_inside_the_interval_reports_its_exact_borders() {
    let (reference, target) = pair_without_skew();
    let mut samples = samples_400hz(-30 * MS, 120 * MS, |_| [0.0, 0.5, 0.0]);
    // Выбрасываем показания строго между 20 мс и 40 мс.
    samples.retain(|sample| sample.time.as_nanos() <= 20 * MS || sample.time.as_nanos() >= 40 * MS);
    let outcome = predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &samples,
    );
    assert_eq!(
        outcome,
        GyroPrediction::Unavailable(GyroUnavailable::Gap {
            missing_from: BoottimeNanos::from_nanos(20 * MS),
            missing_to: BoottimeNanos::from_nanos(40 * MS),
        })
    );
}

#[test]
fn gap_exactly_at_tolerance_is_not_a_gap_but_one_nanosecond_more_is() {
    let (reference, target) = pair_without_skew();
    let geometry = geometry_with(identity_axes());
    let build = |gap_nanos: i64| {
        let mut samples: Vec<GyroSample> = vec![];
        samples.extend(samples_400hz(-30 * MS, 20 * MS, |_| [0.0, 0.5, 0.0]));
        samples.extend(samples_400hz(20 * MS + gap_nanos, 120 * MS, |_| [0.0, 0.5, 0.0]));
        samples
    };
    let at_tolerance = predict(&geometry, &config_with(1), &reference, &target, &build(10 * MS));
    assert!(matches!(at_tolerance, GyroPrediction::Ready(_)), "{at_tolerance:?}");
    let beyond = predict(&geometry, &config_with(1), &reference, &target, &build(10 * MS + 1));
    assert!(
        matches!(beyond, GyroPrediction::Unavailable(GyroUnavailable::Gap { .. })),
        "{beyond:?}"
    );
}

#[test]
fn uncovered_right_edge_reports_gap_from_last_sample_to_interval_end() {
    // Показания кончаются на 40 мс, а интервал идёт до 55 мс: край не покрыт на 15 мс > 10 мс.
    let (reference, target) = pair_without_skew();
    let samples = samples_400hz(-30 * MS, 40 * MS, |_| [0.0, 0.5, 0.0]);
    let outcome = predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &samples,
    );
    assert_eq!(
        outcome,
        GyroPrediction::Unavailable(GyroUnavailable::Gap {
            missing_from: BoottimeNanos::from_nanos(40 * MS),
            missing_to: BoottimeNanos::from_nanos(55 * MS),
        })
    );
}

#[test]
fn edge_within_tolerance_is_held_at_the_last_sample_velocity() {
    // Показания кончаются на 50 мс, интервал — до 55 мс: край (5 мс ≤ 10 мс) держится крайним значением.
    let (reference, target) = pair_without_skew();
    let samples = samples_400hz(-30 * MS, 50 * MS, |_| [0.0, 0.6, 0.0]);
    let motion = ready(predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &samples,
    ));
    assert!(
        (motion.rotation_at_center[1] - 0.03).abs() < 1e-6,
        "{:?}",
        motion.rotation_at_center
    );
}

#[test]
fn unsorted_input_with_duplicate_times_gives_the_same_answer_as_clean_input() {
    let (reference, target) = pair_without_skew();
    let geometry = geometry_with(identity_axes());
    let clean = samples_400hz(-30 * MS, 120 * MS, |time| [0.0, 0.2 + time as f64 * 1e-9, 0.0]);
    let expected = predict(&geometry, &config_with(1), &reference, &target, &clean);
    // Перемешиваем (разворот) и добавляем дубль с ДРУГИМ значением ПЕРЕД настоящим: победить
    // должно последнее по порядку во входе, поэтому настоящее показание идёт после мусорного.
    let mut messy: Vec<GyroSample> = clean.iter().rev().copied().collect();
    let duplicate_time = clean[30].time.as_nanos();
    let position = messy
        .iter()
        .position(|s| s.time.as_nanos() == duplicate_time)
        .expect("есть");
    messy.insert(position, sample(duplicate_time, [9.0, 9.0, 9.0]));
    // После разворота «настоящее» стоит позже «мусорного» — оно и должно победить.
    let outcome = predict(&geometry, &config_with(1), &reference, &target, &messy);
    assert_eq!(outcome, expected);
}

#[test]
fn non_finite_sample_is_dropped_and_leaves_an_honest_gap_instead_of_a_poisoned_rotation() {
    let (reference, target) = pair_without_skew();
    let mut samples = samples_400hz(-30 * MS, 120 * MS, |_| [0.0, 0.5, 0.0]);
    // Портим четыре подряд показания внутри интервала: дыра 12,5 мс > 10 мс.
    for spoiled in samples
        .iter_mut()
        .filter(|s| (20 * MS..30 * MS).contains(&s.time.as_nanos()))
    {
        spoiled.velocity.y_rad_per_s = f32::NAN;
    }
    let outcome = predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &samples,
    );
    assert!(
        matches!(outcome, GyroPrediction::Unavailable(GyroUnavailable::Gap { .. })),
        "{outcome:?}"
    );
}

#[test]
fn input_slice_is_not_modified() {
    let (reference, target) = pair_without_skew();
    let samples = samples_400hz(-30 * MS, 120 * MS, |_| [0.1, 0.2, 0.3]);
    let before = samples.clone();
    let _ = predict(
        &geometry_with(identity_axes()),
        &config_with(8),
        &reference,
        &target,
        &samples,
    );
    assert_eq!(samples, before);
}

#[test]
fn samples_on_both_sides_but_far_from_the_interval_are_a_gap_between_the_nearest_neighbours() {
    // Датчик «завис» на интервале [5, 55] мс: последнее показание на −30 мс, следующее на 100 мс.
    let (reference, target) = pair_without_skew();
    let mut samples = samples_400hz(-130 * MS, -30 * MS, |_| [0.0, 0.5, 0.0]);
    samples.extend(samples_400hz(100 * MS, 200 * MS, |_| [0.0, 0.5, 0.0]));
    let outcome = predict(
        &geometry_with(identity_axes()),
        &config_with(1),
        &reference,
        &target,
        &samples,
    );
    assert_eq!(
        outcome,
        GyroPrediction::Unavailable(GyroUnavailable::Gap {
            missing_from: BoottimeNanos::from_nanos(-30 * MS),
            missing_to: BoottimeNanos::from_nanos(100 * MS),
        })
    );
}

#[test]
fn non_finite_or_inverted_interval_is_its_own_outcome_not_covered() {
    // Показания со всех сторон: раньше NaN-интервал проходил все сравнения (они ложны) и считался покрытым.
    let samples = constant_rate_samples([0.1, 0.0, 0.0]);
    let timeline = super::timeline::GyroTimeline::new(&samples, &identity_axes());
    let gap = std::time::Duration::from_millis(10);
    for (from, to) in [
        (f64::NAN, 10.0 * MS as f64),
        (0.0, f64::INFINITY),
        (20.0 * MS as f64, 10.0 * MS as f64),
    ] {
        assert_eq!(
            timeline.check_coverage(from, to, gap),
            Err(GyroUnavailable::NonFiniteInterval),
            "интервал ({from}, {to})"
        );
    }
    assert_eq!(timeline.check_coverage(0.0, 10.0 * MS as f64, gap), Ok(()));
}
