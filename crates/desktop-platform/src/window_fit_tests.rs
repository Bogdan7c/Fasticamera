//! Тесты вписывания окна и перевода курсора — числами на профиле 1080×2412.

use super::*;

fn phone() -> PhoneScreenProfile {
    PhoneScreenProfile::from_json(
        r#"{
  "schema": "fasticamera.phone-screen/1",
  "device": {"manufacturer": "OnePlus", "model": "CPH2447"},
  "width_px": 1080, "height_px": 2412,
  "safe_area_px": {"left": 0, "top": 156, "right": 0, "bottom": 132},
  "system_gesture_zones_px": {"left": 0, "top": 0, "right": 0, "bottom": 0},
  "provenance": {}
}"#,
    )
    .expect("профиль")
}

fn assert_close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
}

#[test]
fn window_is_limited_by_monitor_height_on_a_landscape_monitor() {
    let fitted = fit_window(
        LogicalSize {
            width: 1920.0,
            height: 1000.0,
        },
        &phone(),
    )
    .expect("окно");

    assert_close(fitted.scale.get(), 1000.0 / 2412.0);
    assert_close(fitted.size.height, 1000.0);
    assert_close(fitted.size.width, 1080.0 * 1000.0 / 2412.0);
}

#[test]
fn window_is_limited_by_width_on_a_narrow_area() {
    let fitted = fit_window(
        LogicalSize {
            width: 400.0,
            height: 3000.0,
        },
        &phone(),
    )
    .expect("окно");

    assert_close(fitted.size.width, 400.0);
    assert_close(fitted.size.height, 400.0 * 2412.0 / 1080.0);
}

#[test]
fn huge_area_gives_natural_size_not_a_stretched_window() {
    let fitted = fit_window(
        LogicalSize {
            width: 8000.0,
            height: 8000.0,
        },
        &phone(),
    )
    .expect("окно");
    assert_eq!(fitted.scale, WindowScale::MAX);
    assert_close(fitted.size.height, 2412.0);
}

#[test]
fn tiny_area_gives_minimum_scale() {
    let fitted = fit_window(
        LogicalSize {
            width: 10.0,
            height: 10.0,
        },
        &phone(),
    )
    .expect("окно");
    assert_eq!(fitted.scale, WindowScale::MIN);
}

#[test]
fn degenerate_available_area_is_a_typed_error() {
    for (width, height) in [(0.0, 100.0), (100.0, -1.0), (f64::NAN, 100.0), (100.0, f64::INFINITY)] {
        let result = fit_window(LogicalSize { width, height }, &phone());
        assert!(
            matches!(result, Err(WindowGeometryError::EmptyArea { .. })),
            "{width} x {height}"
        );
    }
}

#[test]
fn scale_steps_move_by_the_factor_and_stop_at_the_bounds() {
    let scale = WindowScale::new(0.4).expect("масштаб");

    assert_close(scale.larger().get(), 0.5);
    assert_close(scale.larger().smaller().get(), 0.4);
    assert_eq!(WindowScale::MAX.larger(), WindowScale::MAX);
    assert_eq!(WindowScale::MIN.smaller(), WindowScale::MIN);
    assert_eq!(WindowScale::new(7.0).expect("зажим"), WindowScale::MAX);
    assert!(matches!(
        WindowScale::new(0.0),
        Err(WindowGeometryError::InvalidScale(_))
    ));
    assert!(matches!(
        WindowScale::new(f64::NAN),
        Err(WindowGeometryError::InvalidScale(_))
    ));
}

#[test]
fn fitting_monitor_height_gives_full_height_window() {
    let scale = WindowScale::fitting_height(&phone(), 1080.0).expect("масштаб");
    let size = phone().window_size_at(scale);
    assert_close(size.height, 1080.0);
    assert!(WindowScale::fitting_height(&phone(), 0.0).is_err());
}

#[test]
fn dragged_window_size_snaps_to_largest_phone_proportioned_window_inside() {
    let phone = phone();

    // Тянут за высоту: ограничивает высота.
    let tall = snap_to_phone_proportions(
        PhysicalSize {
            width_px: 900,
            height_px: 1206,
        },
        &phone,
    )
    .expect("подгонка");
    assert_eq!(
        tall,
        PhysicalSize {
            width_px: 540,
            height_px: 1206
        }
    );
    // Тянут за ширину: ограничивает ширина.
    let wide = snap_to_phone_proportions(
        PhysicalSize {
            width_px: 270,
            height_px: 5000,
        },
        &phone,
    )
    .expect("подгонка");
    assert_eq!(
        wide,
        PhysicalSize {
            width_px: 270,
            height_px: 603
        }
    );
    assert!(
        wide.width_px <= 270 && wide.height_px <= 5000,
        "окно не вылезает за запрошенное"
    );
    assert!(matches!(
        snap_to_phone_proportions(
            PhysicalSize {
                width_px: 0,
                height_px: 10
            },
            &phone
        ),
        Err(WindowGeometryError::EmptyArea { .. })
    ));
}

/// Подгонка устойчива к повторному применению: окно, подогнанное раз, не «ползёт» на следующих `Resized`
/// (так было с округлением вниз: 440×984 → 440×982 → 439×982 → …), и никогда не больше запрошенного.
#[test]
fn snapping_twice_changes_nothing_and_never_exceeds_the_request() {
    let phone = phone();
    for width_px in (1..=1200).step_by(7).chain([440, 448, 450]) {
        for height_px in (1..=2600).step_by(13).chain([982, 983, 984, 1005, 1008]) {
            let requested = PhysicalSize { width_px, height_px };
            let once = snap_to_phone_proportions(requested, &phone).expect("подгонка");
            let twice = snap_to_phone_proportions(once, &phone).expect("повторная подгонка");
            assert_eq!(twice, once, "{width_px}×{height_px}: повторная подгонка сдвинула окно");
            assert!(
                once.width_px <= width_px && once.height_px <= height_px,
                "{width_px}×{height_px} → {once:?}: окно вылезло за запрошенное"
            );
            assert!(once.width_px >= 1 && once.height_px >= 1);
        }
    }
    // Находка инструмента: 440×984 даёт ближайшее окно с пропорциями телефона, и оно больше не меняется.
    let found = snap_to_phone_proportions(
        PhysicalSize {
            width_px: 440,
            height_px: 984,
        },
        &phone,
    )
    .expect("подгонка");
    assert_eq!(
        found,
        PhysicalSize {
            width_px: 440,
            height_px: 983
        }
    );
}

#[test]
fn cursor_inside_window_maps_proportionally() {
    let window = PhysicalSize {
        width_px: 540,
        height_px: 1206,
    };

    let centre = phone()
        .window_to_surface(
            WindowPoint {
                x_px: 270.0,
                y_px: 603.0,
            },
            window,
        )
        .expect("перевод");
    let corner = phone()
        .window_to_surface(WindowPoint { x_px: 0.0, y_px: 0.0 }, window)
        .expect("перевод");

    assert_eq!(centre.placement, CursorPlacement::Inside);
    assert_eq!((centre.point.x_px, centre.point.y_px), (540.0, 1206.0));
    assert_eq!((corner.point.x_px, corner.point.y_px), (0.0, 0.0));
}

#[test]
fn mapping_uses_each_axis_separately_when_the_compositor_rounded_the_window() {
    // Окно 449×1000 вместо идеального 447,8×1000: растяжение по осям разное.
    let mapped = phone()
        .window_to_surface(
            WindowPoint {
                x_px: 224.5,
                y_px: 500.0,
            },
            PhysicalSize {
                width_px: 449,
                height_px: 1000,
            },
        )
        .expect("перевод");
    assert_eq!((mapped.point.x_px, mapped.point.y_px), (540.0, 1206.0));
}

#[test]
fn cursor_outside_window_is_clamped_to_the_screen_edge_and_marked_outside() {
    let window = PhysicalSize {
        width_px: 540,
        height_px: 1206,
    };
    for (x_px, y_px, expected) in [
        (-30.0, 600.0, (0.0, 1200.0)),
        (900.0, 600.0, (1079.0, 1200.0)),
        (270.0, -1.0, (540.0, 0.0)),
        (270.0, 5000.0, (540.0, 2411.0)),
    ] {
        let mapped = phone()
            .window_to_surface(WindowPoint { x_px, y_px }, window)
            .expect("перевод");
        assert_eq!(mapped.placement, CursorPlacement::Outside, "({x_px}, {y_px})");
        assert_eq!((mapped.point.x_px, mapped.point.y_px), expected, "({x_px}, {y_px})");
    }
}

#[test]
fn last_window_pixel_is_inside_and_next_one_is_outside() {
    let window = PhysicalSize {
        width_px: 540,
        height_px: 1206,
    };
    let inside = phone()
        .window_to_surface(
            WindowPoint {
                x_px: 539.9,
                y_px: 1205.9,
            },
            window,
        )
        .expect("перевод");
    let outside = phone()
        .window_to_surface(
            WindowPoint {
                x_px: 540.0,
                y_px: 10.0,
            },
            window,
        )
        .expect("перевод");
    assert_eq!(inside.placement, CursorPlacement::Inside);
    assert_eq!(outside.placement, CursorPlacement::Outside);
}

#[test]
fn empty_window_and_nan_point_are_typed_errors_not_division_by_zero() {
    let point = WindowPoint { x_px: 1.0, y_px: 1.0 };
    assert!(matches!(
        phone().window_to_surface(
            point,
            PhysicalSize {
                width_px: 0,
                height_px: 100
            }
        ),
        Err(WindowGeometryError::EmptyArea { .. })
    ));
    assert!(matches!(
        phone().window_to_surface(
            WindowPoint {
                x_px: f64::NAN,
                y_px: 1.0
            },
            PhysicalSize {
                width_px: 10,
                height_px: 10
            }
        ),
        Err(WindowGeometryError::NonFinitePoint { .. })
    ));
}
