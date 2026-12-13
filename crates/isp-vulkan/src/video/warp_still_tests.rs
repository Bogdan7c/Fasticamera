//! Перевод «неподвижной камеры» в координаты мозаики: чистая арифметика, без GPU. Главное свойство — перевод ТОЧНО
//! совпадает с тем, как те же узлы переводит `plane_position_of_node` (узел «неподвижной камеры» обязан лечь в ту же
//! точку мозаики, иначе сдвиг считался бы от другого нуля).

use ash::vk;
use camera_contract::geometry::PixelSize;

use super::{WarpStillReference, still_in_plane_coordinates, still_stage_words};
use crate::plane_mapping::{PlaneMapping, ReducedPlane};
use crate::video::warp::plane_position_of_node;

const SENSOR: PixelSize = PixelSize::new(4096, 3072);

fn reduced(origin_px: (f32, f32), step: (f32, f32)) -> PlaneMapping {
    PlaneMapping::Reduced(ReducedPlane {
        sensor_valid_size: SENSOR,
        origin_px,
        sensor_px_per_plane_px: step,
    })
}

/// Окно `0.5 × 0.375` сенсора с левым верхним углом `(0.25, 0.3)`.
const STILL: WarpStillReference = WarpStillReference {
    scale: [0.5, 0.375],
    offset: [0.25, 0.3],
};

fn planes() -> Vec<(&'static str, PlaneMapping, vk::Offset2D)> {
    vec![
        (
            "Native, без смещения",
            PlaneMapping::Native,
            vk::Offset2D { x: 0, y: 0 },
        ),
        ("Native, смещение", PlaneMapping::Native, vk::Offset2D { x: 16, y: 32 }),
        (
            "Reduced, одинаковый шаг",
            reduced((40.0, 16.0), (1.6, 1.6)),
            vk::Offset2D { x: 0, y: 0 },
        ),
        (
            "Reduced, разный шаг по осям",
            reduced((12.5, 7.25), (1.25, 2.0)),
            vk::Offset2D { x: 0, y: 0 },
        ),
    ]
}

#[test]
fn the_translated_still_camera_lands_where_the_same_uv_node_lands_for_every_plane_kind() {
    for (label, plane, origin) in planes() {
        let in_plane = still_in_plane_coordinates(STILL, plane, SENSOR, origin);
        for out in [(0.0_f32, 0.0_f32), (1.0, 0.0), (0.0, 1.0), (0.37, 0.81), (1.0, 1.0)] {
            // Узел «неподвижной камеры» в `uv` источника → в мозаику штатной формулой узлов.
            let source = (
                out.0 * STILL.scale[0] + STILL.offset[0],
                out.1 * STILL.scale[1] + STILL.offset[1],
            );
            let (expected_x, expected_y) = plane_position_of_node(plane, source, SENSOR, origin);
            let got_x = in_plane.scale[0] * f64::from(out.0) + in_plane.offset[0];
            let got_y = in_plane.scale[1] * f64::from(out.1) + in_plane.offset[1];
            // `plane_position_of_node` считает в `f32` (у Native), мы — в `f64`: расхождение — округление `f32`.
            assert!(
                (got_x - f64::from(expected_x)).abs() < 2e-3,
                "{label}: x {got_x} против {expected_x}"
            );
            assert!(
                (got_y - f64::from(expected_y)).abs() < 2e-3,
                "{label}: y {got_y} против {expected_y}"
            );
        }
    }
}

#[test]
fn a_reduced_plane_scales_the_window_by_the_plane_step_not_by_one() {
    // Окно в долях сенсора переводится в пиксели плоскости делением на шаг: у шага 2 окно вдвое меньше в пикселях.
    let native = still_in_plane_coordinates(STILL, PlaneMapping::Native, SENSOR, vk::Offset2D { x: 0, y: 0 });
    let halved = still_in_plane_coordinates(
        STILL,
        reduced((0.0, 0.0), (2.0, 2.0)),
        SENSOR,
        vk::Offset2D { x: 0, y: 0 },
    );
    assert!((native.scale[0] - 0.5 * 4096.0).abs() < 1e-9);
    assert!((halved.scale[0] - 0.5 * 4096.0 / 2.0).abs() < 1e-9);
    assert!((halved.scale[1] - 0.375 * 3072.0 / 2.0).abs() < 1e-9);
}

#[test]
fn stage_words_carry_the_f32_bits_and_a_known_flag_and_reject_non_finite_input() {
    let in_plane = still_in_plane_coordinates(STILL, PlaneMapping::Native, SENSOR, vk::Offset2D { x: 8, y: 4 });
    let words = *still_stage_words(in_plane).as_array();
    assert_eq!(f32::from_bits(words[0]), in_plane.scale[0] as f32);
    assert_eq!(f32::from_bits(words[1]), in_plane.scale[1] as f32);
    assert_eq!(f32::from_bits(words[2]), in_plane.offset[0] as f32);
    assert_eq!(f32::from_bits(words[3]), in_plane.offset[1] as f32);
    assert_eq!(words[4], 1, "признак «отображение передано»");
    let mut broken = in_plane;
    broken.offset[1] = f64::NAN;
    assert_eq!(
        still_stage_words(broken).as_array()[4],
        0,
        "мусор не превращается в сдвиг"
    );
}
