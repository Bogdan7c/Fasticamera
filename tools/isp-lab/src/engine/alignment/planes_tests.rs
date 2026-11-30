//! Тесты плоскостей вида «Совмещение»: перенос, знак, края, средние (без GPU).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение"
)]

use camera_motion::image_align::LumaLevel;
use camera_motion::{BufferPoint, TargetToReference};

use super::{AlignmentPlanes, LumaWhite, PlanesError, PlanesInput};

const SIDE: u32 = 48;

/// Гладкая сцена с «пятном», яркость в единицах уровня (белое — 1000).
fn scene(x: f64, y: f64) -> f32 {
    let blob = (-((x - 20.0).powi(2) + (y - 24.0).powi(2)) / 40.0).exp();
    (100.0 + 400.0 * blob + 50.0 * (x / 7.0).sin() + 30.0 * (y / 5.0).cos()) as f32
}

fn level_of(shift_x_px: f64, shift_y_px: f64) -> LumaLevel {
    let pixels = (0..SIDE)
        .flat_map(|row| (0..SIDE).map(move |column| (column, row)))
        .map(|(column, row)| scene(f64::from(column) - shift_x_px, f64::from(row) - shift_y_px))
        .collect();
    LumaLevel {
        width: SIDE,
        height: SIDE,
        pixels,
        buffer_px_per_pixel: 2.0,
        origin_in_buffer: BufferPoint::new(0.0, 0.0),
    }
}

fn white() -> LumaWhite {
    LumaWhite::from_sensor_levels(250, [0; 4]).unwrap()
}

fn input<'a>(current: &'a LumaLevel, previous: &'a LumaLevel, transform: &'a TargetToReference) -> PlanesInput<'a> {
    PlanesInput {
        current,
        previous,
        transform,
        white: white(),
    }
}

#[test]
fn white_is_four_whites_minus_the_black_sum_and_refuses_an_empty_span() {
    assert_eq!(
        LumaWhite::from_sensor_levels(1023, [64; 4]).unwrap().value(),
        4.0 * 1023.0 - 256.0
    );
    assert!(LumaWhite::from_sensor_levels(64, [64; 4]).is_none());
    assert!(LumaWhite::from_sensor_levels(10, [64; 4]).is_none());
}

#[test]
fn the_true_transform_removes_the_difference_and_identity_leaves_it() {
    // Текущий кадр = прошлый, сдвинутый на 3 пикселя уровня (6 пикселей буфера) вправо: точка цели x лежит в
    // прошлом кадре на 6 пикселей буфера левее — `map(p) = p − (6, 0)`.
    let previous = level_of(0.0, 0.0);
    let current = level_of(3.0, 0.0);
    let truth = TargetToReference::translation(-6.0, 0.0);
    let aligned = AlignmentPlanes::build(input(&current, &previous, &truth)).unwrap();
    let identity = AlignmentPlanes::build(input(&current, &previous, &TargetToReference::IDENTITY)).unwrap();
    assert!(
        aligned.means.aligned_percent < 1.0e-3,
        "с верным переносом разность {} % белого",
        aligned.means.aligned_percent
    );
    assert!(
        identity.means.aligned_percent > 1.0,
        "без переноса разность должна быть заметной: {} %",
        identity.means.aligned_percent
    );
    // «Без совмещения» считается по тем же пикселям, что и «с совмещением»: у верного переноса часть пикселей ушла за
    // край прошлого кадра (6 пикселей буфера = 3 столбца уровня), у переноса «ничего» — нет.
    assert_eq!(aligned.means.compared_pixels, u64::from((SIDE - 3) * SIDE));
    assert_eq!(identity.means.compared_pixels, u64::from(SIDE * SIDE));
    assert!(aligned.means.unaligned_percent > 1.0);
    // Верный перенос не оставляет разности ни в одном пикселе, прошлый кадр — настоящий.
    let worst = aligned
        .current
        .iter()
        .zip(&aligned.previous_aligned)
        .map(|(now, before)| (now - before).abs())
        .fold(0.0_f32, f32::max);
    assert!(worst < 1.0e-4, "наибольшее расхождение {worst}");
}

#[test]
fn the_wrong_sign_of_the_shift_is_visibly_worse_than_the_right_one() {
    let previous = level_of(0.0, 0.0);
    let current = level_of(3.0, 0.0);
    let right = AlignmentPlanes::build(input(&current, &previous, &TargetToReference::translation(-6.0, 0.0))).unwrap();
    let flipped =
        AlignmentPlanes::build(input(&current, &previous, &TargetToReference::translation(6.0, 0.0))).unwrap();
    assert!(flipped.means.aligned_percent > 10.0 * right.means.aligned_percent.max(1.0e-3));
}

#[test]
fn pixels_mapped_outside_the_previous_frame_are_excluded_and_shown_as_no_difference() {
    let previous = level_of(0.0, 0.0);
    let current = level_of(0.0, 0.0);
    // Перенос на 20 пикселей буфера (10 пикселей уровня): левые 10 столбцов уходят за край прошлого кадра.
    let planes =
        AlignmentPlanes::build(input(&current, &previous, &TargetToReference::translation(-20.0, 0.0))).unwrap();
    let inside = (SIDE - 10) * SIDE;
    assert_eq!(planes.means.compared_pixels, u64::from(inside));
    for row in 0..SIDE as usize {
        for column in 0..10 {
            let index = row * SIDE as usize + column;
            assert_eq!(
                planes.previous_aligned[index], planes.current[index],
                "({column}, {row})"
            );
        }
    }
}

#[test]
fn mean_differences_use_percent_of_white_on_the_same_pixels() {
    // Однородные кадры: текущий 200, прошлый 150 при белом 1000 → разность ровно 5 % белого с переносом «ничего».
    let flat = |value: f32| LumaLevel {
        width: 8,
        height: 8,
        pixels: vec![value; 64],
        buffer_px_per_pixel: 2.0,
        origin_in_buffer: BufferPoint::new(0.0, 0.0),
    };
    let current = flat(200.0);
    let previous = flat(150.0);
    let planes = AlignmentPlanes::build(input(&current, &previous, &TargetToReference::IDENTITY)).unwrap();
    assert!((planes.means.aligned_percent - 5.0).abs() < 1.0e-4);
    assert!((planes.means.unaligned_percent - 5.0).abs() < 1.0e-4);
    assert!(planes.current.iter().all(|value| (*value - 0.2).abs() < 1.0e-6));
}

#[test]
fn mismatched_or_empty_levels_are_named_errors() {
    let small = LumaLevel {
        width: 4,
        height: 4,
        pixels: vec![0.0; 16],
        buffer_px_per_pixel: 2.0,
        origin_in_buffer: BufferPoint::new(0.0, 0.0),
    };
    let big = level_of(0.0, 0.0);
    assert_eq!(
        AlignmentPlanes::build(input(&small, &big, &TargetToReference::IDENTITY)).unwrap_err(),
        PlanesError::SizeMismatch {
            current: (4, 4),
            previous: (SIDE, SIDE)
        }
    );
    let broken = LumaLevel {
        pixels: vec![0.0; 3],
        ..small.clone()
    };
    assert_eq!(
        AlignmentPlanes::build(input(&broken, &broken, &TargetToReference::IDENTITY)).unwrap_err(),
        PlanesError::EmptyLevel
    );
}
