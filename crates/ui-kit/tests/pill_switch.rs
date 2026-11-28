#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Переключатель-«пилюля»: ход ползунка во времени, посадка точно в конец, Reduce Motion — прыжок.

use ui_core::time::MotionPreference;
use ui_kit::list::{PillSwitch, SwitchState};
use ui_kit::tokens::UiKitTokens;

mod common;
use common::*;

fn switch(state: SwitchState, motion: MotionPreference) -> PillSwitch {
    let tokens = UiKitTokens::default();
    PillSwitch::new(state, &env(&tokens, motion), ms(0)).unwrap()
}

#[test]
fn toggle_moves_the_knob_over_time_and_lands_exactly_on_the_end() {
    let mut pill = switch(SwitchState::Off, MotionPreference::Full);
    assert_eq!(pill.knob_progress(ms(0)), 0.0);
    assert!(!pill.is_animating(ms(0)));
    pill.set_state(SwitchState::On, ms(0)).unwrap();
    assert_eq!(pill.state(), SwitchState::On);
    // В момент переключения ползунок ещё на месте, затем едет, не выходя за 0..1.
    assert_eq!(pill.knob_progress(ms(0)), 0.0);
    let samples: Vec<f32> = (1..=30).map(|step| pill.knob_progress(ms(step * 10))).collect();
    assert!(samples.iter().all(|value| (0.0..=1.0).contains(value)), "{samples:?}");
    assert!(samples[5] > 0.0 && samples[5] < 1.0, "в середине пути: {}", samples[5]);
    assert!(samples[10] > samples[2], "ползунок движется к правому краю");
    assert!(pill.is_animating(ms(50)));
    // Через 5 с — ровно 1.0 (не 0.99999), анимация закончена.
    assert_eq!(pill.knob_progress(ms(5000)), 1.0);
    assert!(!pill.is_animating(ms(5000)));
}

#[test]
fn reduced_motion_jumps_on_the_same_frame() {
    let mut pill = switch(SwitchState::Off, MotionPreference::Reduced);
    pill.set_state(SwitchState::On, ms(100)).unwrap();
    assert_eq!(pill.knob_progress(ms(100)), 1.0);
    assert!(!pill.is_animating(ms(100)));
    pill.set_state(SwitchState::Off, ms(200)).unwrap();
    assert_eq!(pill.knob_progress(ms(200)), 0.0);
}

#[test]
fn motion_preference_can_change_on_the_fly() {
    let mut pill = switch(SwitchState::Off, MotionPreference::Full);
    pill.set_motion(MotionPreference::Reduced);
    pill.set_state(SwitchState::On, ms(0)).unwrap();
    assert_eq!(pill.knob_progress(ms(0)), 1.0);
}

#[test]
fn same_state_is_a_no_op_and_does_not_restart_the_animation() {
    let mut pill = switch(SwitchState::Off, MotionPreference::Full);
    pill.set_state(SwitchState::On, ms(0)).unwrap();
    let before = pill.knob_progress(ms(120));
    pill.set_state(SwitchState::On, ms(100)).unwrap();
    assert_eq!(pill.knob_progress(ms(120)), before);
}

#[test]
fn retargeting_in_flight_returns_exactly_to_the_start() {
    let mut pill = switch(SwitchState::Off, MotionPreference::Full);
    pill.set_state(SwitchState::On, ms(0)).unwrap();
    let midway = pill.knob_progress(ms(80));
    assert!(midway > 0.0 && midway < 1.0);
    pill.set_state(SwitchState::Off, ms(80)).unwrap();
    // Без скачка в момент переключения назад...
    assert!((pill.knob_progress(ms(80)) - midway).abs() < 1e-3);
    // ...и точная посадка в ноль.
    assert_eq!(pill.knob_progress(ms(6000)), 0.0);
    assert_eq!(SwitchState::Off.toggled(), SwitchState::On);
    assert_eq!(SwitchState::On.toggled(), SwitchState::Off);
}
