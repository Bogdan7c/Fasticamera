//! Тесты «мышь → касания»: выданные касания с координатами, фазами, указателями и временем.

use super::*;

const SURFACE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};
/// Порог начала щипка в пикселях экрана: 10 pt × (1080 / 440) px на pt.
const PINCH_START_THRESHOLD_PX: f32 = 10.0 * 1080.0 / 440.0;

fn at(millis: i64) -> MonotonicNanos {
    MonotonicNanos::from_nanos(millis * 1_000_000)
}

fn inside(x_px: f32, y_px: f32) -> PointerInput {
    PointerInput::Moved(CursorMapping {
        point: SurfacePoint { x_px, y_px },
        placement: CursorPlacement::Inside,
    })
}

fn outside(x_px: f32, y_px: f32) -> PointerInput {
    PointerInput::Moved(CursorMapping {
        point: SurfacePoint { x_px, y_px },
        placement: CursorPlacement::Outside,
    })
}

fn pressed() -> PointerInput {
    PointerInput::LeftButton(ButtonState::Pressed)
}

fn released() -> PointerInput {
    PointerInput::LeftButton(ButtonState::Released)
}

fn translator() -> PointerTranslator {
    PointerTranslator::new(SURFACE)
}

/// Кратко: (указатель, фаза, x, y).
fn shape(touches: &[TouchSample]) -> Vec<(i32, TouchPhase, f32, f32)> {
    touches
        .iter()
        .map(|sample| {
            (
                sample.pointer.value(),
                sample.phase,
                sample.position.x_px,
                sample.position.y_px,
            )
        })
        .collect()
}

fn distance(pair: &[TouchSample]) -> f32 {
    (pair[1].position.x_px - pair[0].position.x_px).abs()
}

#[test]
fn left_button_is_pointer_zero_began_moved_ended_with_exact_positions_and_times() {
    let mut mouse = translator();
    assert!(
        mouse.handle(inside(10.0, 20.0), at(0)).is_empty(),
        "движение без кнопки не касание"
    );

    let down = mouse.handle(pressed(), at(1));
    let moved = mouse.handle(inside(30.0, 40.0), at(2));
    let up = mouse.handle(released(), at(3));

    assert_eq!(shape(&down), vec![(0, TouchPhase::Began, 10.0, 20.0)]);
    assert_eq!(shape(&moved), vec![(0, TouchPhase::Moved, 30.0, 40.0)]);
    assert_eq!(shape(&up), vec![(0, TouchPhase::Ended, 30.0, 40.0)]);
    assert_eq!((down[0].time, moved[0].time, up[0].time), (at(1), at(2), at(3)));
    assert!(!mouse.is_gesture_active());
}

#[test]
fn holding_the_button_emits_nothing_until_release() {
    let mut mouse = translator();
    mouse.handle(inside(100.0, 200.0), at(0));
    mouse.handle(pressed(), at(1));

    for frame in 1..=40 {
        assert!(
            mouse.on_frame(at(frame * 16)).is_empty(),
            "удержание не шлёт касаний само"
        );
    }
    let up = mouse.handle(released(), at(700));

    assert_eq!(shape(&up), vec![(0, TouchPhase::Ended, 100.0, 200.0)]);
    assert_eq!(
        up[0].time,
        at(700),
        "палец отпущен через 700 мс — долгое нажатие видно по времени"
    );
}

#[test]
fn press_outside_the_window_starts_nothing_and_its_release_is_ignored() {
    let mut mouse = translator();
    mouse.handle(outside(0.0, 500.0), at(0));

    assert!(mouse.handle(pressed(), at(1)).is_empty());
    assert!(!mouse.is_gesture_active());
    assert!(
        mouse.handle(inside(50.0, 50.0), at(2)).is_empty(),
        "возврат курсора не оживляет отвергнутый клик"
    );
    assert!(mouse.handle(released(), at(3)).is_empty());
}

#[test]
fn dragging_out_of_the_window_continues_at_the_clamped_edge_point() {
    let mut mouse = translator();
    mouse.handle(inside(500.0, 500.0), at(0));
    mouse.handle(pressed(), at(1));

    let dragged_out = mouse.handle(outside(1079.0, 500.0), at(2));
    let released_out = mouse.handle(released(), at(3));

    assert_eq!(shape(&dragged_out), vec![(0, TouchPhase::Moved, 1079.0, 500.0)]);
    assert_eq!(shape(&released_out), vec![(0, TouchPhase::Ended, 1079.0, 500.0)]);
}

#[test]
fn one_wheel_click_up_spreads_two_fingers_symmetrically_beyond_the_pinch_threshold() {
    let mut mouse = translator();
    mouse.handle(inside(540.0, 1200.0), at(0));

    let first = mouse.handle(PointerInput::Wheel { lines: 1.0 }, at(10));

    assert_eq!(
        shape(&first),
        vec![
            (1, TouchPhase::Began, 420.0, 1200.0),
            (2, TouchPhase::Began, 660.0, 1200.0),
            (1, TouchPhase::Moved, 400.0, 1200.0),
            (2, TouchPhase::Moved, 680.0, 1200.0),
        ]
    );
    let change = distance(&first[2..]) - distance(&first[..2]);
    assert!(
        change >= PINCH_START_THRESHOLD_PX,
        "один щелчок даёт {change} px, нужно ≥ {PINCH_START_THRESHOLD_PX}"
    );
    assert!(first.iter().all(|sample| sample.time == at(10)));
    assert!(mouse.is_gesture_active());
}

#[test]
fn wheel_down_closes_the_fingers_and_gesture_ends_only_after_the_idle_period() {
    let mut mouse = translator();
    mouse.handle(inside(540.0, 1200.0), at(0));
    mouse.handle(PointerInput::Wheel { lines: 1.0 }, at(10));

    let closing = mouse.handle(PointerInput::Wheel { lines: -3.0 }, at(60));
    assert_eq!(
        shape(&closing),
        vec![
            (1, TouchPhase::Moved, 460.0, 1200.0),
            (2, TouchPhase::Moved, 620.0, 1200.0)
        ],
        "полуразвод 140 − 60 = 80"
    );

    assert!(mouse.on_frame(at(60 + 149)).is_empty(), "простой 149 мс — жест идёт");
    let ended = mouse.on_frame(at(60 + 150));
    assert_eq!(
        shape(&ended),
        vec![
            (1, TouchPhase::Ended, 460.0, 1200.0),
            (2, TouchPhase::Ended, 620.0, 1200.0)
        ]
    );
    assert!(!mouse.is_gesture_active());
    assert!(mouse.on_frame(at(1000)).is_empty(), "второго конца нет");
}

#[test]
fn wheel_pinch_stays_anchored_where_it_began_while_the_cursor_wanders() {
    let mut mouse = translator();
    mouse.handle(inside(540.0, 1200.0), at(0));
    mouse.handle(PointerInput::Wheel { lines: 1.0 }, at(10));

    assert!(
        mouse.handle(inside(900.0, 100.0), at(20)).is_empty(),
        "движение курсора щипок не двигает"
    );
    let next = mouse.handle(PointerInput::Wheel { lines: 1.0 }, at(30));

    assert_eq!(
        shape(&next),
        vec![
            (1, TouchPhase::Moved, 380.0, 1200.0),
            (2, TouchPhase::Moved, 700.0, 1200.0)
        ]
    );
}

#[test]
fn wheel_spread_is_clamped_to_the_screen_and_the_fingers_never_collapse() {
    let mut mouse = translator();
    mouse.handle(inside(540.0, 1200.0), at(0));

    let huge_up = mouse.handle(PointerInput::Wheel { lines: 1000.0 }, at(1));
    let spread = distance(&huge_up[2..]);
    assert_eq!(
        spread, 1079.0,
        "левый палец у края 0, правый у края 1079 — за экран не выходят"
    );
    assert!(
        mouse.handle(PointerInput::Wheel { lines: 1.0 }, at(2)).is_empty(),
        "упёрлись в границу: новых касаний нет, но жест жив"
    );

    let huge_down = mouse.handle(PointerInput::Wheel { lines: -100_000.0 }, at(3));
    assert_eq!(distance(&huge_down), 2.0 * MIN_HALF_SEPARATION_PX);
}

#[test]
fn wheel_nonsense_values_and_wheel_outside_the_window_do_nothing() {
    let mut mouse = translator();
    mouse.handle(inside(540.0, 1200.0), at(0));
    for lines in [0.0, f32::NAN, f32::INFINITY] {
        assert!(mouse.handle(PointerInput::Wheel { lines }, at(1)).is_empty(), "{lines}");
    }
    assert!(!mouse.is_gesture_active());

    mouse.handle(outside(5000.0, 5000.0), at(2));
    assert!(mouse.handle(PointerInput::Wheel { lines: 1.0 }, at(3)).is_empty());
}

#[test]
fn ctrl_drag_pinches_around_the_press_point_and_follows_horizontal_cursor_shift_one_to_one() {
    let mut mouse = translator();
    mouse.handle(inside(500.0, 900.0), at(0));
    mouse.handle(PointerInput::Ctrl(ButtonState::Pressed), at(0));

    let down = mouse.handle(pressed(), at(1));
    assert_eq!(
        shape(&down),
        vec![
            (1, TouchPhase::Began, 380.0, 900.0),
            (2, TouchPhase::Began, 620.0, 900.0)
        ]
    );

    let spread = mouse.handle(inside(600.0, 950.0), at(2));
    assert_eq!(
        shape(&spread),
        vec![
            (1, TouchPhase::Moved, 330.0, 900.0),
            (2, TouchPhase::Moved, 670.0, 900.0)
        ],
        "курсор вправо на 100 px — расстояние +100 px (полуразвод +50), вертикаль якоря не меняется"
    );
    assert_eq!(distance(&spread) - distance(&down), 100.0);

    let squeezed = mouse.handle(inside(-2000.0, 950.0), at(3));
    assert_eq!(
        distance(&squeezed),
        2.0 * MIN_HALF_SEPARATION_PX,
        "пальцы не сходятся в точку"
    );

    let up = mouse.handle(released(), at(4));
    assert!(up.iter().all(|sample| sample.phase == TouchPhase::Ended));
    assert_eq!(up.len(), 2);
    assert!(!mouse.is_gesture_active());
}

#[test]
fn ctrl_state_changes_during_a_gesture_do_not_switch_it() {
    let mut mouse = translator();
    mouse.handle(inside(500.0, 900.0), at(0));
    mouse.handle(pressed(), at(1));
    mouse.handle(PointerInput::Ctrl(ButtonState::Pressed), at(2));
    let moved = mouse.handle(inside(520.0, 910.0), at(3));
    assert_eq!(
        shape(&moved),
        vec![(0, TouchPhase::Moved, 520.0, 910.0)],
        "палец остался пальцем"
    );
    mouse.handle(released(), at(4));

    mouse.handle(PointerInput::Ctrl(ButtonState::Pressed), at(5));
    mouse.handle(pressed(), at(6));
    mouse.handle(PointerInput::Ctrl(ButtonState::Released), at(7));
    let still_pinch = mouse.handle(inside(560.0, 910.0), at(8));
    assert_eq!(still_pinch.len(), 2, "щипок дожил до конца, хотя Ctrl отпустили");
}

#[test]
fn press_during_a_wheel_pinch_ends_it_first_and_then_starts_the_finger() {
    let mut mouse = translator();
    mouse.handle(inside(540.0, 1200.0), at(0));
    mouse.handle(PointerInput::Wheel { lines: 1.0 }, at(10));

    let touches = mouse.handle(pressed(), at(20));

    assert_eq!(
        shape(&touches),
        vec![
            (1, TouchPhase::Ended, 400.0, 1200.0),
            (2, TouchPhase::Ended, 680.0, 1200.0),
            (0, TouchPhase::Began, 540.0, 1200.0),
        ]
    );
}

#[test]
fn fingers_of_a_pinch_near_the_edge_are_kept_on_the_screen() {
    let mut mouse = translator();
    mouse.handle(inside(50.0, 300.0), at(0));

    let first = mouse.handle(PointerInput::Wheel { lines: 1.0 }, at(1));

    assert!(
        first
            .iter()
            .all(|sample| (0.0..=1079.0).contains(&sample.position.x_px))
    );
    assert_eq!(first[0].position.x_px, 0.0);
    assert_eq!(first[1].position.x_px, 170.0);
    assert_eq!(first[2].position.x_px, 0.0, "левый палец зажат краем и после сдвига");
    assert_eq!(first[3].position.x_px, 190.0);
}

#[test]
fn cursor_leaving_cancels_every_active_pointer_and_only_those() {
    let mut finger = translator();
    finger.handle(inside(200.0, 300.0), at(0));
    finger.handle(pressed(), at(1));
    assert_eq!(
        shape(&finger.handle(PointerInput::CursorLeft, at(2))),
        vec![(0, TouchPhase::Cancelled, 200.0, 300.0)]
    );
    assert!(
        finger.handle(released(), at(3)).is_empty(),
        "после отмены отпускание ничего не шлёт"
    );

    let mut wheel = translator();
    wheel.handle(inside(540.0, 1200.0), at(0));
    wheel.handle(PointerInput::Wheel { lines: 1.0 }, at(1));
    let cancelled = wheel.handle(PointerInput::CursorLeft, at(2));
    assert_eq!(
        shape(&cancelled),
        vec![
            (1, TouchPhase::Cancelled, 400.0, 1200.0),
            (2, TouchPhase::Cancelled, 680.0, 1200.0)
        ]
    );
    assert!(
        wheel.on_frame(at(1000)).is_empty(),
        "завершения по простою после отмены нет"
    );

    let mut idle = translator();
    assert!(
        idle.handle(PointerInput::CursorLeft, at(0)).is_empty(),
        "без жеста отменять нечего"
    );
}

#[test]
fn focus_loss_cancels_the_gesture_and_forgets_a_held_ctrl() {
    let mut mouse = translator();
    mouse.handle(inside(500.0, 900.0), at(0));
    mouse.handle(PointerInput::Ctrl(ButtonState::Pressed), at(0));
    mouse.handle(pressed(), at(1));

    let cancelled = mouse.handle(PointerInput::FocusLost, at(2));
    assert_eq!(cancelled.len(), 2);
    assert!(cancelled.iter().all(|sample| sample.phase == TouchPhase::Cancelled));

    mouse.handle(inside(500.0, 900.0), at(3));
    let down = mouse.handle(pressed(), at(4));
    assert_eq!(
        shape(&down),
        vec![(0, TouchPhase::Began, 500.0, 900.0)],
        "Ctrl забыт: это палец, а не щипок"
    );
}

#[test]
fn duplicate_press_and_release_without_press_are_ignored() {
    let mut mouse = translator();
    mouse.handle(inside(10.0, 10.0), at(0));
    assert!(mouse.handle(released(), at(1)).is_empty());
    assert_eq!(mouse.handle(pressed(), at(2)).len(), 1);
    assert!(
        mouse.handle(pressed(), at(3)).is_empty(),
        "второе нажатие подряд — дубль"
    );
}
