//! Проверки перевода клавиш и колеса.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — способ сообщить о провале"
)]

use winit::dpi::PhysicalPosition;

use super::*;

#[test]
fn volume_and_arrow_keys_map_to_phone_keys_regardless_of_ctrl() {
    for ctrl in [ButtonState::Pressed, ButtonState::Released] {
        assert_eq!(
            classify_key(KeyCode::PageUp, ctrl),
            Some(KeyAction::Phone(DesktopKey::PageUp))
        );
        assert_eq!(
            classify_key(KeyCode::PageDown, ctrl),
            Some(KeyAction::Phone(DesktopKey::PageDown))
        );
        assert_eq!(
            classify_key(KeyCode::ArrowLeft, ctrl),
            Some(KeyAction::Phone(DesktopKey::ArrowLeft))
        );
        assert_eq!(
            classify_key(KeyCode::ArrowRight, ctrl),
            Some(KeyAction::Phone(DesktopKey::ArrowRight))
        );
        assert_eq!(
            classify_key(KeyCode::ArrowUp, ctrl),
            Some(KeyAction::Phone(DesktopKey::ArrowUp))
        );
        assert_eq!(
            classify_key(KeyCode::ArrowDown, ctrl),
            Some(KeyAction::Phone(DesktopKey::ArrowDown))
        );
    }
}

#[test]
fn window_scale_shortcuts_need_ctrl_and_accept_the_numpad() {
    let ctrl = ButtonState::Pressed;
    assert_eq!(
        classify_key(KeyCode::Equal, ctrl),
        Some(KeyAction::Window(ScaleStep::Larger))
    );
    assert_eq!(
        classify_key(KeyCode::NumpadAdd, ctrl),
        Some(KeyAction::Window(ScaleStep::Larger))
    );
    assert_eq!(
        classify_key(KeyCode::Minus, ctrl),
        Some(KeyAction::Window(ScaleStep::Smaller))
    );
    assert_eq!(
        classify_key(KeyCode::NumpadSubtract, ctrl),
        Some(KeyAction::Window(ScaleStep::Smaller))
    );
    assert_eq!(
        classify_key(KeyCode::Digit0, ctrl),
        Some(KeyAction::Window(ScaleStep::FitHeight))
    );
    assert_eq!(
        classify_key(KeyCode::Numpad0, ctrl),
        Some(KeyAction::Window(ScaleStep::FitHeight))
    );
    for bare in [KeyCode::Equal, KeyCode::Minus, KeyCode::Digit0] {
        assert_eq!(
            classify_key(bare, ButtonState::Released),
            None,
            "{bare:?} без Ctrl ничего не значит"
        );
    }
    assert_eq!(classify_key(KeyCode::KeyA, ctrl), None);
}

#[test]
fn ctrl_b_toggles_background_and_bare_b_means_nothing() {
    assert_eq!(
        classify_key(KeyCode::KeyB, ButtonState::Pressed),
        Some(KeyAction::ToggleBackground)
    );
    assert_eq!(classify_key(KeyCode::KeyB, ButtonState::Released), None);
}

#[test]
fn wheel_lines_keep_the_sign_and_convert_touchpad_pixels() {
    assert_eq!(wheel_lines(MouseScrollDelta::LineDelta(0.0, 2.0)), 2.0);
    assert_eq!(wheel_lines(MouseScrollDelta::LineDelta(5.0, -1.0)), -1.0);
    let touchpad = MouseScrollDelta::PixelDelta(PhysicalPosition::new(3.0, 80.0));
    assert_eq!(wheel_lines(touchpad), 2.0);
    let down = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -20.0));
    assert_eq!(wheel_lines(down), -0.5);
}

#[test]
fn element_state_maps_to_button_state() {
    assert_eq!(button_state(ElementState::Pressed), ButtonState::Pressed);
    assert_eq!(button_state(ElementState::Released), ButtonState::Released);
}
