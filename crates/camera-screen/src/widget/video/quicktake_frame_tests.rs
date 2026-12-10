//! Рампа и геометрия полос рамки QuickTake: чистые функции без экрана.

use shell_contract::clock::MonotonicNanos;
use ui_core::geometry::Rect;
use video_contract::{PhotoFrameShape, file_window_in_photo_frame};

use super::{Ramp, RampTarget, outside_window_bars};

fn at_ms(value: i64) -> MonotonicNanos {
    MonotonicNanos::from_nanos(value * 1_000_000)
}

const RAMP_MS: f64 = 200.0;

#[test]
fn ramp_that_never_started_is_hidden() {
    assert_eq!(Ramp::default().level_at(RAMP_MS, at_ms(5_000)), 0.0);
}

#[test]
fn shown_ramp_rises_linearly_and_stops_at_full_depth() {
    let ramp = Ramp {
        target: RampTarget::Shown,
        level_at_change: 0.0,
        changed_at: Some(at_ms(1_000)),
    };
    assert_eq!(ramp.level_at(RAMP_MS, at_ms(1_000)), 0.0);
    assert!((ramp.level_at(RAMP_MS, at_ms(1_100)) - 0.5).abs() < 1e-6);
    assert_eq!(ramp.level_at(RAMP_MS, at_ms(1_200)), 1.0);
    assert_eq!(
        ramp.level_at(RAMP_MS, at_ms(9_000)),
        1.0,
        "выше полной глубины не растёт"
    );
}

#[test]
fn hidden_ramp_falls_from_the_level_it_reached_and_never_goes_below_zero() {
    let ramp = Ramp {
        target: RampTarget::Hidden,
        level_at_change: 0.4,
        changed_at: Some(at_ms(2_000)),
    };
    assert!(
        (ramp.level_at(RAMP_MS, at_ms(2_000)) - 0.4).abs() < 1e-6,
        "уход начинается с достигнутого"
    );
    // Через 100 мс уход прошёл бы 0,5 глубины, а осталось 0,4: ниже нуля уровень не уходит.
    assert_eq!(ramp.level_at(RAMP_MS, at_ms(2_100)), 0.0);
    let slower = Ramp {
        level_at_change: 1.0,
        ..ramp
    };
    assert!(
        (slower.level_at(RAMP_MS, at_ms(2_100)) - 0.5).abs() < 1e-6,
        "с полной глубины за полрампы — половина"
    );
    assert_eq!(ramp.level_at(RAMP_MS, at_ms(3_000)), 0.0);
}

#[test]
fn a_clock_step_back_does_not_push_the_level_outside_the_range() {
    let ramp = Ramp {
        target: RampTarget::Shown,
        level_at_change: 0.3,
        changed_at: Some(at_ms(1_000)),
    };
    assert!((ramp.level_at(RAMP_MS, at_ms(500)) - 0.3).abs() < 1e-6);
}

#[test]
fn portrait_frame_gets_left_and_right_bars_and_landscape_gets_top_and_bottom() {
    let window = file_window_in_photo_frame(PhotoFrameShape::FourByThree);
    let portrait = Rect::from_xywh(0.0, 100.0, 300.0, 400.0);
    let [left, right] = outside_window_bars(portrait, window);
    assert_eq!((left.min_x(), left.size.width, left.size.height), (0.0, 37.5, 400.0));
    assert_eq!((right.min_x(), right.max_x(), right.size.height), (262.5, 300.0, 400.0));
    assert_eq!((left.min_y(), right.min_y()), (100.0, 100.0));

    let landscape = Rect::from_xywh(10.0, 0.0, 400.0, 300.0);
    let [top, bottom] = outside_window_bars(landscape, window);
    assert_eq!((top.min_y(), top.size.height, top.size.width), (0.0, 37.5, 400.0));
    assert_eq!((bottom.min_y(), bottom.max_y()), (262.5, 300.0));
}
