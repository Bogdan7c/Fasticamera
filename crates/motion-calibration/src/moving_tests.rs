use camera_motion::BufferPoint;

use super::*;
use crate::settings::MeasureSettings;

const WIDTH: u32 = 128;
const HEIGHT: u32 = 96;

/// Гладкая фактура; `shift_x` — на сколько пикселей уровня содержимое сдвинуто.
fn texture(column: f64, row: f64) -> f32 {
    (1000.0 + 300.0 * (0.3 * column).sin() * (0.2 * row).cos() + 100.0 * (0.7 * column + 0.5 * row).sin()) as f32
}

fn level_from(function: impl Fn(f64, f64) -> f32) -> LumaLevel {
    let mut pixels = Vec::new();
    for row in 0..HEIGHT {
        for column in 0..WIDTH {
            pixels.push(function(f64::from(column), f64::from(row)));
        }
    }
    LumaLevel {
        width: WIDTH,
        height: HEIGHT,
        pixels,
        buffer_px_per_pixel: 2.0,
        origin_in_buffer: BufferPoint::new(0.0, 0.0),
    }
}

/// Ответ картинки без плиток: шум оценивается по всем пикселям.
fn aligned(transform: &TargetToReference) -> AlignedPair<'_> {
    AlignedPair { transform, tiles: &[] }
}

fn settings() -> MovingSettings {
    MeasureSettings::default().moving
}

#[test]
fn identical_frames_have_no_moving_blocks_and_unit_gain() {
    let frame = level_from(texture);
    let measure = measure_moving(
        &frame,
        &frame,
        aligned(&TargetToReference::IDENTITY),
        (1, 1),
        &settings(),
    )
    .unwrap();
    assert_eq!(measure.moving_block_share, 0.0);
    assert!((measure.gain - 1.0).abs() < 1e-6);
    assert!(measure.row_swing.unwrap() < 1e-6);
    assert_eq!(
        measure.noise_sigma,
        settings().noise_floor,
        "нулевой шум поднимается до нижней границы"
    );
}

#[test]
fn transform_is_applied_in_the_target_to_reference_direction() {
    // Цель видит содержимое опорного, сдвинутое влево на 3 пикселя уровня: target(i) = reference(i + 3).
    // Значит, точка цели p была в опорном кадре в p + 6 px буфера: перенос translation(+6, 0).
    let reference = level_from(texture);
    let target = level_from(|x, y| texture(x + 3.0, y));
    let correct = measure_moving(
        &reference,
        &target,
        aligned(&TargetToReference::translation(6.0, 0.0)),
        (1, 1),
        &settings(),
    )
    .unwrap();
    assert_eq!(correct.moving_block_share, 0.0);
    let wrong_sign = measure_moving(
        &reference,
        &target,
        aligned(&TargetToReference::translation(-6.0, 0.0)),
        (1, 1),
        &settings(),
    )
    .unwrap();
    // Шум разности — мера несовпадения: при верном знаке он на нижней границе, при обратном — сотни.
    assert_eq!(correct.noise_sigma, settings().noise_floor);
    assert!(
        wrong_sign.noise_sigma > 100.0,
        "обратный знак переноса должен давать огромный остаток: {wrong_sign:?}"
    );
}

#[test]
fn a_changed_patch_marks_exactly_its_blocks() {
    let reference = level_from(texture);
    // Заплатка 16×16 уровня на границах блоков 8×8: ровно четыре блока из 16×12.
    let target = level_from(|x, y| {
        if (32.0..48.0).contains(&x) && (16.0..32.0).contains(&y) {
            texture(x, y) + 400.0
        } else {
            texture(x, y)
        }
    });
    let measure = measure_moving(
        &reference,
        &target,
        aligned(&TargetToReference::IDENTITY),
        (1, 1),
        &settings(),
    )
    .unwrap();
    assert_eq!(measure.blocks_checked, 16 * 12);
    assert!((measure.moving_block_share - 4.0 / 192.0).abs() < 1e-9, "{measure:?}");
}

#[test]
fn row_brightness_modulation_is_reported_as_swing() {
    let reference = level_from(texture);
    // Строки целевого кадра светлеют и темнеют на ±5 % (как полосы света сети).
    let target = level_from(|x, y| texture(x, y) * (1.0 + 0.05 * (y * 0.2).sin() as f32));
    let measure = measure_moving(
        &reference,
        &target,
        aligned(&TargetToReference::IDENTITY),
        (1, 1),
        &settings(),
    )
    .unwrap();
    let swing = measure.row_swing.unwrap();
    assert!((swing - 0.1).abs() < 0.02, "размах ±5 % ≈ 0,1: {swing}");
}

#[test]
fn black_frames_have_no_gain_and_are_reported_as_no_signal() {
    let black = level_from(|_, _| 0.0);
    let result = measure_moving(
        &black,
        &black,
        aligned(&TargetToReference::IDENTITY),
        (1, 1),
        &settings(),
    );
    assert_eq!(result, Err(MovingFailure::NoSignal));
}

#[test]
fn transform_throwing_everything_out_of_frame_is_too_few_pixels() {
    let frame = level_from(texture);
    let result = measure_moving(
        &frame,
        &frame,
        aligned(&TargetToReference::translation(5000.0, 0.0)),
        (1, 1),
        &settings(),
    );
    assert_eq!(result, Err(MovingFailure::TooFewValidPixels));
}
