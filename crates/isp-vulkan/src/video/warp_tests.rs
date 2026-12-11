//! Тесты перевода узлов сетки варпа в индексы пикселей плоскости: чистая арифметика, без GPU.

use ash::vk;
use camera_contract::geometry::PixelSize;

use super::plane_position_of_node;
use crate::plane_mapping::{PlaneMapping, ReducedPlane};

const SENSOR: PixelSize = PixelSize::new(512, 384);

fn reduced(origin_px: (f32, f32), step: f32) -> PlaneMapping {
    PlaneMapping::Reduced(ReducedPlane {
        sensor_valid_size: SENSOR,
        origin_px,
        sensor_px_per_plane_px: (step, step),
    })
}

#[test]
fn a_native_plane_places_nodes_by_the_image_offset_exactly_as_before() {
    let node = (0.37_f32, 0.61_f32);
    let origin = vk::Offset2D { x: 16, y: 32 };
    let (mx, my) = plane_position_of_node(PlaneMapping::Native, node, SENSOR, origin);
    // Прежняя формула, побитово: `u · W − смещение − ½`.
    assert_eq!(mx, node.0 * 512.0 - 16.0 - 0.5);
    assert_eq!(my, node.1 * 384.0 - 32.0 - 0.5);
}

#[test]
fn a_reduced_plane_puts_the_box_centre_of_a_cell_at_that_cells_mosaic_index() {
    let (origin, step) = ((40.0_f32, 16.0_f32), 1.6_f32);
    let mapping = reduced(origin, step);
    for cell in [0_u32, 5, 90] {
        // Центр блока ячейки `cell` на сенсоре: начало + `2 · шаг · (cell + ½)` пикселей.
        let sensor_x = f64::from(origin.0) + 2.0 * f64::from(step) * (f64::from(cell) + 0.5);
        let sensor_y = f64::from(origin.1) + 2.0 * f64::from(step) * (f64::from(cell) + 0.5);
        let node = ((sensor_x / 512.0) as f32, (sensor_y / 384.0) as f32);
        let (mx, my) = plane_position_of_node(mapping, node, SENSOR, vk::Offset2D { x: 0, y: 0 });
        // Центр ячейки в индексах мозаики: пиксели `2c` и `2c + 1`, середина — `2c + ½`.
        let expected = 2.0 * cell as f32 + 0.5;
        assert!((mx - expected).abs() < 1e-3, "ячейка {cell}: x {mx}, ждали {expected}");
        assert!((my - expected).abs() < 1e-3, "ячейка {cell}: y {my}, ждали {expected}");
    }
}

#[test]
fn rounding_the_virtual_area_used_to_move_a_reduced_plane_but_the_exact_mapping_does_not() {
    // Поле читают от 40 px с шагом `1.0625` (зум `1.5×` стенда). «Виртуальная» область округлена до чётных пикселей
    // (`512 / 1.0625 ≈ 481.9 → 482`), виртуальное смещение — тоже (`40 / 1.0625 ≈ 37.6 → 38`).
    let (origin, step) = (40.0_f32, 1.0625_f32);
    let virtual_size = PixelSize::new(482, 362);
    let virtual_origin = vk::Offset2D { x: 38, y: 38 };
    let node = (0.5_f32, 0.5_f32);
    let (legacy_x, _) = plane_position_of_node(PlaneMapping::Native, node, virtual_size, virtual_origin);
    let (exact_x, _) = plane_position_of_node(reduced((origin, origin), step), node, SENSOR, virtual_origin);
    // Центр сенсора (256 px) лежит в `(256 − 40) / 1.0625 = 203.29` пикселях плоскости, индекс — `202.79`.
    let truth = (256.0 - origin) / step - 0.5;
    assert!(
        (exact_x - truth).abs() < 1e-3,
        "точное соответствие даёт {exact_x}, истина {truth}"
    );
    assert!(
        (legacy_x - truth).abs() > 0.2,
        "округлённая виртуальная область уводила узел на {} пикселя плоскости",
        (legacy_x - truth).abs()
    );
}
