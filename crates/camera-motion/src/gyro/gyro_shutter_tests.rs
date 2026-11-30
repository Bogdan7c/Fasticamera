//! Тесты перекоса затвора: полосы по высоте кадра против одной гомографии на кадр.

use super::test_support::*;
use super::{GyroPrediction, predict};
use crate::units::BufferPoint;

/// Ускорение вокруг оси y камеры: ω(t) = ACCELERATION · t (t в секундах от нуля шкалы).
const ACCELERATION: f64 = 10.0;

fn accelerating_samples() -> Vec<shell_contract::motion::GyroSample> {
    samples_400hz(-50 * MS, 250 * MS, |time| [0.0, ACCELERATION * time as f64 * 1e-9, 0.0])
}

/// Угол камеры к моменту t: θ = ½·a·t² — независимое от кода интегрирование.
fn orientation_at(time_nanos: f64) -> Matrix {
    let seconds = time_nanos * 1e-9;
    rodrigues([0.0, 0.5 * ACCELERATION * seconds * seconds, 0.0])
}

/// Истинный пиксель опорного кадра для пикселя цели в строке `row`: точка мира видна целью
/// в момент её строки и опорным кадром в момент той же строки.
fn truth(
    reference: &crate::timing::FrameTiming,
    target: &crate::timing::FrameTiming,
    pixel: BufferPoint,
) -> BufferPoint {
    let none = crate::units::ClockOffset::ZERO;
    let world = mul_vec(
        &orientation_at(target.row_mid_exposure_nanos(pixel.y, none)),
        pixel_ray(pixel),
    );
    project(&orientation_at(reference.row_mid_exposure_nanos(pixel.y, none)), world)
}

fn ready_transform(
    bands: u32,
    reference: &crate::timing::FrameTiming,
    target: &crate::timing::FrameTiming,
) -> crate::TargetToReference {
    match predict(
        &geometry_with(identity_axes()),
        &config_with(bands),
        reference,
        target,
        &accelerating_samples(),
    ) {
        GyroPrediction::Ready(motion) => motion.transform,
        GyroPrediction::Unavailable(reason) => panic!("{reason:?}"),
    }
}

#[test]
fn eight_bands_cut_the_top_and_bottom_error_that_one_band_leaves_under_acceleration() {
    // Перекос 30 мс, интервал 100 мс, угловая скорость растёт: поворот между кадрами вверху
    // и внизу разный (разница ≈ f·a·интервал·перекос = 1651·10·0,1·0,03 ≈ 50 px на весь кадр).
    let (reference, target) = (frame(0, 10, 30), frame(100 * MS, 10, 30));
    let one_band = ready_transform(1, &reference, &target);
    let eight_bands = ready_transform(8, &reference, &target);
    let top = BufferPoint::new(FRAME_COLUMNS / 2.0, 100.0);
    let bottom = BufferPoint::new(FRAME_COLUMNS / 2.0, f64::from(FRAME_ROWS) - 100.0);
    for (name, point) in [("верх", top), ("низ", bottom)] {
        let expected = truth(&reference, &target, point);
        let error_one = one_band.map(point).distance_to(expected).pixels();
        let error_eight = eight_bands.map(point).distance_to(expected).pixels();
        assert!(
            error_one > 10.0,
            "{name}: одна полоса должна ошибаться заметно, ошибка {error_one} px"
        );
        // Остаток — кривизна tan(Δθ) по высоте кадра (линейная поправка её не ловит): ≈ 0,8 px
        // против ≈ 23 px у одной полосы.
        assert!(
            error_eight < 1.0,
            "{name}: восемь полос должны сходиться, ошибка {error_eight} px"
        );
        assert!(
            error_eight * 10.0 < error_one,
            "{name}: полосы дают выигрыш не менее чем в 10 раз: {error_one} → {error_eight}"
        );
    }
    // Середина кадра верна в обоих режимах.
    let center = BufferPoint::new(FRAME_COLUMNS / 2.0, f64::from(FRAME_ROWS) / 2.0);
    let expected_center = truth(&reference, &target, center);
    assert!(one_band.map(center).distance_to(expected_center).pixels() < 0.05);
    let center_error_eight = eight_bands.map(center).distance_to(expected_center).pixels();
    assert!(center_error_eight < 1.0, "центр, 8 полос: {center_error_eight} px");
}

#[test]
fn bands_report_the_rotation_of_every_band() {
    let (reference, target) = (frame(0, 10, 30), frame(100 * MS, 10, 30));
    let GyroPrediction::Ready(motion) = predict(
        &geometry_with(identity_axes()),
        &config_with(8),
        &reference,
        &target,
        &accelerating_samples(),
    ) else {
        panic!("ждали готовый ответ")
    };
    assert_eq!(motion.bands.len(), 8);
    let band_height = f64::from(FRAME_ROWS) / 8.0;
    for (index, band) in motion.bands.iter().enumerate() {
        assert!((band.row - (index as f64 + 0.5) * band_height).abs() < 1e-9);
    }
    // Поворот растёт сверху вниз (скорость нарастает): полосы упорядочены строго по возрастанию.
    assert!(
        motion
            .bands
            .windows(2)
            .all(|pair| pair[1].rotation[1] > pair[0].rotation[1])
    );
}

#[test]
fn constant_velocity_gives_the_same_transform_for_one_and_eight_bands() {
    // Перекос у кадров одинаков и сокращается: поворот не зависит от строки.
    let (reference, target) = (frame(0, 10, 30), frame(100 * MS, 10, 30));
    let samples = samples_400hz(-50 * MS, 250 * MS, |_| [0.3, 0.5, -0.2]);
    let transform_for = |bands: u32| match predict(
        &geometry_with(identity_axes()),
        &config_with(bands),
        &reference,
        &target,
        &samples,
    ) {
        GyroPrediction::Ready(motion) => motion.transform,
        GyroPrediction::Unavailable(reason) => panic!("{reason:?}"),
    };
    let (one, eight) = (transform_for(1), transform_for(8));
    for point in probe_points() {
        assert!(
            one.map(point).distance_to(eight.map(point)).pixels() < 1e-6,
            "{point:?}"
        );
    }
}

#[test]
fn zero_bands_is_treated_as_one() {
    let (reference, target) = (frame(0, 10, 30), frame(100 * MS, 10, 30));
    let GyroPrediction::Ready(motion) = predict(
        &geometry_with(identity_axes()),
        &config_with(0),
        &reference,
        &target,
        &accelerating_samples(),
    ) else {
        panic!("ждали готовый ответ")
    };
    assert_eq!(motion.bands.len(), 1);
}

#[test]
fn absurd_band_count_is_clamped_to_the_limit() {
    let (reference, target) = (frame(0, 10, 30), frame(100 * MS, 10, 30));
    let GyroPrediction::Ready(motion) = predict(
        &geometry_with(identity_axes()),
        &config_with(u32::MAX),
        &reference,
        &target,
        &accelerating_samples(),
    ) else {
        panic!("ждали готовый ответ")
    };
    assert_eq!(motion.bands.len(), super::MAX_ROLLING_SHUTTER_BANDS as usize);
}
