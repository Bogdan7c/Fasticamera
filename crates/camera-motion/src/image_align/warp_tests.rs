//! Перенос опорного уровня на сетку цели: значения по переносу, явное «вне кадра», начало мозаики.

use super::{LumaLevel, WarpedSample, warp_reference_onto_target};
use crate::transform::TargetToReference;
use crate::units::BufferPoint;

/// Уровень 8×6 с яркостью `10·столбец + строка` (линейная — билинейное чтение точно) и началом `origin`.
fn ramp_level(origin: BufferPoint) -> LumaLevel {
    let (width, height) = (8_u32, 6_u32);
    LumaLevel {
        width,
        height,
        pixels: (0..height)
            .flat_map(|row| (0..width).map(move |column| (10 * column + row) as f32))
            .collect(),
        buffer_px_per_pixel: 2.0,
        origin_in_buffer: origin,
    }
}

#[test]
fn half_pixel_shift_reads_between_pixels_and_marks_the_far_edge_outside() {
    let level = ramp_level(BufferPoint::new(0.0, 0.0));
    // Сдвиг на 1 пиксель буфера = полпикселя уровня вправо.
    let warped = warp_reference_onto_target(&level, &level, &TargetToReference::translation(1.0, 0.0));
    assert_eq!(
        warped.at(0, 0),
        Some(WarpedSample::Inside(5.0)),
        "между столбцами 0 и 1"
    );
    assert_eq!(warped.at(3, 2), Some(WarpedSample::Inside(37.0)));
    // Последний столбец: опорная точка правее центра последнего пикселя — сравнивать не с чем.
    assert_eq!(warped.at(7, 2), Some(WarpedSample::OutsideReference));
    assert_eq!(warped.at(8, 0), None, "вне сетки цели");
}

#[test]
fn mosaic_origin_is_respected_on_both_sides() {
    // Опорный уровень начинается на 4 пикселя буфера (2 пикселя уровня) правее цели: тождественный
    // перенос в координатах буфера читает опорный столбец на 2 левее.
    let target = ramp_level(BufferPoint::new(0.0, 0.0));
    let reference = ramp_level(BufferPoint::new(4.0, 0.0));
    let warped = warp_reference_onto_target(&reference, &target, &TargetToReference::IDENTITY);
    assert_eq!(
        warped.at(5, 1),
        Some(WarpedSample::Inside(31.0)),
        "столбец 5 цели = столбец 3 опорного"
    );
    assert_eq!(
        warped.at(1, 1),
        Some(WarpedSample::OutsideReference),
        "левее начала опорного"
    );
}

#[test]
fn non_finite_transform_is_outside_not_zero() {
    let level = ramp_level(BufferPoint::new(0.0, 0.0));
    let broken = TargetToReference::translation(f64::NAN, 0.0);
    let warped = warp_reference_onto_target(&level, &level, &broken);
    assert!(
        warped
            .samples
            .iter()
            .all(|&sample| sample == WarpedSample::OutsideReference)
    );
}
