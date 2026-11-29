//! Тесты геометрии вида: шторка, бок о бок, вписывание и увеличение.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в тестах падение и есть сообщение о провале"
)]

use super::*;

const FRAME: PixelExtent = PixelExtent {
    width: 4096,
    height: 3072,
};

#[test]
fn fit_shows_the_whole_frame_and_corners_map_to_frame_corners() {
    let window = PixelExtent {
        width: 1024,
        height: 768,
    };
    let placement = Placement::new(
        window,
        FRAME,
        ComparisonLayout::Single(Side::Right),
        ViewTransform::fit(FRAME),
    );
    let panel = placement.panels[0].unwrap();
    assert!((panel.scale - 0.25).abs() < 1e-12);
    assert_eq!(
        placement.hit(0, 0),
        Some(WindowHit {
            side: Side::Right,
            frame_pixel: [2, 2]
        })
    );
    // Масштаб ¼: пиксель окна покрывает 4×4 пикселя кадра, его центр — в (4094, 3070).
    assert_eq!(placement.hit(1023, 767).map(|hit| hit.frame_pixel), Some([4094, 3070]));
}

#[test]
fn shutter_splits_sides_at_the_boundary() {
    let window = PixelExtent {
        width: 1000,
        height: 750,
    };
    let placement = Placement::new(
        window,
        FRAME,
        ComparisonLayout::Shutter { split: 0.3 },
        ViewTransform::fit(FRAME),
    );
    assert_eq!(placement.shutter_x, Some(300));
    assert_eq!(placement.hit(299, 100).map(|hit| hit.side), Some(Side::Left));
    assert_eq!(placement.hit(300, 100).map(|hit| hit.side), Some(Side::Right));
    // Обе стороны шторки смотрят на один и тот же кадр без сдвига: соседние пиксели окна — соседние места кадра.
    let left = placement.hit(299, 100).unwrap().frame_pixel;
    let right = placement.hit(300, 100).unwrap().frame_pixel;
    assert!(right[0] >= left[0] && right[0] - left[0] <= 5, "{left:?} {right:?}");
}

#[test]
fn side_by_side_shows_the_same_frame_point_in_both_panels() {
    let window = PixelExtent {
        width: 1200,
        height: 600,
    };
    let view = ViewTransform {
        zoom: Zoom::percent(400),
        center: [2000.0, 1500.0],
        rotation: Rotation::None,
    };
    let placement = Placement::new(window, FRAME, ComparisonLayout::SideBySide, view);
    let left = placement.hit(300, 300).unwrap();
    let right = placement.hit(900, 300).unwrap();
    assert_eq!(left.side, Side::Left);
    assert_eq!(right.side, Side::Right);
    assert_eq!(left.frame_pixel, right.frame_pixel);
    assert_eq!(left.frame_pixel, [2000, 1500]);
}

#[test]
fn zoom_is_nearest_pixel_and_clamped() {
    assert_eq!(Zoom::percent(50), Zoom::Percent(100));
    assert_eq!(Zoom::percent(5000), Zoom::Percent(800));
    let window = PixelExtent {
        width: 800,
        height: 800,
    };
    let view = ViewTransform {
        zoom: Zoom::percent(800),
        center: [100.0, 100.0],
        rotation: Rotation::None,
    };
    let placement = Placement::new(window, FRAME, ComparisonLayout::Single(Side::Left), view);
    // 800 %: восемь пикселей окна подряд — один пиксель кадра.
    let row: Vec<u32> = (400..416)
        .map(|x| placement.hit(x, 400).unwrap().frame_pixel[0])
        .collect();
    assert_eq!(row, [vec![100; 8], vec![101; 8]].concat());
}

#[test]
fn outside_the_frame_is_no_hit() {
    let window = PixelExtent {
        width: 800,
        height: 800,
    };
    let view = ViewTransform {
        zoom: Zoom::percent(100),
        center: [10.0, 10.0],
        rotation: Rotation::None,
    };
    let placement = Placement::new(window, FRAME, ComparisonLayout::Single(Side::Left), view);
    assert_eq!(placement.hit(0, 0), None);
    assert!(placement.hit(400, 400).is_some());
}

#[test]
fn quarter_turn_fits_the_rotated_frame_and_maps_corners_like_a_turned_picture() {
    let window = PixelExtent {
        width: 768,
        height: 1024,
    };
    let rotated = ViewTransform::fit_rotated(FRAME, Rotation::Clockwise90);
    let placement = Placement::new(window, FRAME, ComparisonLayout::Single(Side::Left), rotated);
    // Повёрнутый кадр 3072×4096 вписывается в 768×1024 с масштабом ¼ (без поворота было бы 768 / 4096).
    assert!((placement.panels[0].unwrap().scale - 0.25).abs() < 1e-12);
    // 90° по часовой: левый верхний угол кадра — в правом верхнем углу окна, левый нижний — в левом верхнем.
    assert_eq!(placement.hit(767, 0).unwrap().frame_pixel, [2, 2]);
    assert_eq!(placement.hit(0, 0).unwrap().frame_pixel, [2, 3070]);
    assert_eq!(placement.hit(767, 1023).unwrap().frame_pixel, [4094, 2]);
}

#[test]
fn rotation_steps_are_inverse_and_follow_sensor_orientation() {
    use camera_contract::geometry::SensorOrientation;
    for rotation in [
        Rotation::None,
        Rotation::Clockwise90,
        Rotation::Half,
        Rotation::Clockwise270,
    ] {
        assert_eq!(rotation.turned_clockwise().turned_counterclockwise(), rotation);
        assert_eq!(
            rotation.turned_clockwise().quarter_turns(),
            (rotation.quarter_turns() + 1) % 4
        );
    }
    assert_eq!(
        Rotation::upright_for(SensorOrientation::Degrees90),
        Rotation::Clockwise90
    );
    assert_eq!(
        Rotation::upright_for(SensorOrientation::Degrees270),
        Rotation::Clockwise270
    );
    // Смещение экрана → кадра и обратно (три поворота по 90° = 270°).
    let offset = [3.0, -5.0];
    let back = Rotation::Clockwise270.screen_to_frame(Rotation::Clockwise90.screen_to_frame(offset));
    assert_eq!(Rotation::Half.screen_to_frame(back), [-offset[0], -offset[1]]);
}
