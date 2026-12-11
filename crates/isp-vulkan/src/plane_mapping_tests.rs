//! Тесты соответствия плоскости сенсору: чистая арифметика, без GPU.

use camera_contract::geometry::PixelSize;

use super::{PlaneMapping, ReducedPlane};

fn reduced(step: (f32, f32)) -> PlaneMapping {
    PlaneMapping::Reduced(ReducedPlane {
        sensor_valid_size: PixelSize::new(512, 384),
        origin_px: (0.0, 16.0),
        sensor_px_per_plane_px: step,
    })
}

#[test]
fn a_native_plane_has_the_ideal_bayer_phases_and_unit_step() {
    let mapping = PlaneMapping::Native;
    assert_eq!(mapping.sensor_px_per_plane_px(), (1.0, 1.0));
    // Фаза 0 — на пикселе `2c`, фаза 1 — на `2c + 1`: ровно то, что ждал хвост до пакета `P1d` (побитово).
    assert_eq!(mapping.phase_offsets(), ((0.0, 1.0), (0.0, 1.0)));
}

#[test]
fn a_reduced_plane_with_unit_step_equals_the_native_one() {
    assert_eq!(
        reduced((1.0, 1.0)).phase_offsets(),
        PlaneMapping::Native.phase_offsets()
    );
}

#[test]
fn each_phase_of_a_reduced_plane_sits_where_the_box_average_of_that_phase_has_its_centre() {
    let step = 1.6_f32;
    let ((x0, x1), _) = reduced((step, step)).phase_offsets();
    for (phase, offset) in [(0.0_f32, x0), (1.0_f32, x1)] {
        // Центр тяжести усреднённой фазы ячейки `c` в пикселях сенсора от начала поля: центр блока `2·step·(c + ½)`
        // плюс смещение пикселя фазы внутри ячейки `phase − ½`. Тот же пиксель, выведенный из индекса мозаики плоскости.
        for cell in [0.0_f32, 3.0, 17.0] {
            let from_box = 2.0 * step * (cell + 0.5) + phase - 0.5;
            let from_plane_index = step * (2.0 * cell + offset + 0.5);
            assert!(
                (from_box - from_plane_index).abs() < 1e-4,
                "фаза {phase}, ячейка {cell}: блок даёт {from_box}, индекс плоскости {from_plane_index}"
            );
        }
    }
}

#[test]
fn the_phases_of_a_reduced_plane_are_closer_than_the_ideal_bayer_ones_and_symmetric_about_the_cell_centre() {
    let ((x0, x1), (y0, y1)) = reduced((1.6, 2.0)).phase_offsets();
    // Центр ячейки в индексах мозаики — `0.5`: фазы лежат по обе стороны от него на одинаковом расстоянии.
    assert!(((x0 + x1) / 2.0 - 0.5).abs() < 1e-6 && ((y0 + y1) / 2.0 - 0.5).abs() < 1e-6);
    assert!(x1 - x0 < 1.0 && y1 - y0 < 1.0, "при шаге больше 1 фазы сближены");
    assert!(
        (x1 - x0 - 1.0 / 1.6).abs() < 1e-6,
        "расстояние между фазами — `1 / шаг`"
    );
    assert!((y1 - y0 - 1.0 / 2.0).abs() < 1e-6, "по каждой оси свой шаг");
}
