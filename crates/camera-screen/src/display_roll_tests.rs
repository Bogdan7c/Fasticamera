//! Тесты поворота показа: знак, увеличение, обратимость и отказ от негодных фактов.

use super::*;

fn roll_degrees(degrees: f32, zoom: f32) -> DisplayRoll {
    DisplayRoll::from_applied(degrees.to_radians(), zoom)
}

fn assert_close(actual: (f64, f64), expected: (f64, f64)) {
    assert!(
        (actual.0 - expected.0).abs() < 1e-4 && (actual.1 - expected.1).abs() < 1e-4,
        "ждали {expected:?}, получили {actual:?}"
    );
}

#[test]
fn without_a_roll_every_offset_comes_back_bit_for_bit() {
    let none = DisplayRoll::NONE;
    for offset in [(0.0, 0.0), (123.456_789, -78.9), (f64::MIN_POSITIVE, 1e-300)] {
        assert_eq!(none.frame_offset_of_screen(offset).0.to_bits(), offset.0.to_bits());
        assert_eq!(none.frame_offset_of_screen(offset).1.to_bits(), offset.1.to_bits());
        assert_eq!(none.screen_offset_of_frame(offset).0.to_bits(), offset.0.to_bits());
        assert_eq!(none.screen_offset_of_frame(offset).1.to_bits(), offset.1.to_bits());
    }
    assert!(none.is_none());
    // Ровно нулевой угол с любым увеличением — тоже «без поворота»: арифметика не запускается.
    assert!(DisplayRoll::from_applied(0.0, 1.3).is_none());
}

#[test]
fn a_clockwise_roll_makes_a_tap_right_of_centre_hit_the_frame_right_of_centre_and_above_it() {
    // Угол +10° по часовой, увеличение 1,2: тап в 100 pt правее центра.
    // c = cos 10° / 1,2 = 0,820 673; s = sin 10° / 1,2 = 0,144 707 (посчитано вручную, не формулой кода).
    let roll = roll_degrees(10.0, 1.2);
    let frame = roll.frame_offset_of_screen((100.0, 0.0));
    assert_close(frame, (82.0673, -14.4707));
    assert!(
        frame.1 < 0.0,
        "ось y смотрит вниз: отрицательное смещение — ВЫШЕ центра"
    );
}

#[test]
fn a_tap_straight_below_centre_hits_the_frame_below_and_to_the_right() {
    // Тап в 100 pt ниже центра (dy > 0): d' = (s·dy, c·dy) — правее и ниже.
    let roll = roll_degrees(10.0, 1.2);
    assert_close(roll.frame_offset_of_screen((0.0, 100.0)), (14.4707, 82.0673));
}

#[test]
fn the_zoom_pulls_the_frame_point_toward_the_centre() {
    // Без поворота, но с увеличением нулевого угла быть не может (NONE); при заметном угле точка кадра ближе к центру
    // экрана, чем без увеличения: |d'| = |d| / zoom.
    let roll = roll_degrees(30.0, 1.5);
    let (fx, fy) = roll.frame_offset_of_screen((60.0, -80.0));
    assert!(
        (fx.hypot(fy) - 100.0 / 1.5).abs() < 1e-3,
        "длина смещения делится на увеличение"
    );
}

#[test]
fn screen_and_frame_offsets_round_trip_both_ways() {
    for (degrees, zoom) in [(10.0, 1.2), (-25.0, 1.6), (75.0, 2.4)] {
        let roll = roll_degrees(degrees, zoom);
        for screen in [(0.0, 0.0), (120.0, 0.0), (-80.0, 150.0), (30.0, -210.0)] {
            let frame = roll.frame_offset_of_screen(screen);
            assert_close(roll.screen_offset_of_frame(frame), screen);
        }
        for frame in [(10.0, 20.0), (-50.0, 5.0), (0.0, -90.0)] {
            let screen = roll.screen_offset_of_frame(frame);
            assert_close(roll.frame_offset_of_screen(screen), frame);
        }
    }
}

#[test]
fn unusable_facts_degrade_to_no_roll_instead_of_rotating_by_garbage() {
    assert!(DisplayRoll::from_applied(f32::NAN, 1.2).is_none());
    assert!(DisplayRoll::from_applied(0.2, f32::INFINITY).is_none());
    assert!(DisplayRoll::from_applied(f32::INFINITY, 1.2).is_none());
    assert!(
        DisplayRoll::from_applied(0.2, 0.5).is_none(),
        "увеличение меньше единицы невозможно"
    );
    assert!(!DisplayRoll::from_applied(0.2, 1.2).is_none());
}
