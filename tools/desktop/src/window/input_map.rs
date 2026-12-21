//! Перевод событий winit в нейтральные типы `desktop-platform` (FR116): клавиши, колесо, кнопки.
//!
//! Это чистые функции: никакого окна и приложения. Раскладка клавиш — по ФИЗИЧЕСКОМУ положению (`KeyCode`),
//! а не по символу: Ctrl+= работает и на русской раскладке.

use desktop_platform::input::keys::DesktopKey;
use desktop_platform::input::pointer::ButtonState;
use winit::event::{ElementState, MouseScrollDelta};
use winit::keyboard::KeyCode;

/// Сколько пикселей прокрутки тачпада считается одной «строкой» колеса. Колесо мыши присылает целые строки
/// (`LineDelta`), тачпад — пиксели (`PixelDelta`). Щелчок колеса ≈ 40 px прокрутки тачпада — то же значение, что в
/// пробе sim-02, где его подбирали руками: меньше — щипок от лёгкого касания, больше — тачпад вяло зумит.
pub const TOUCHPAD_PIXELS_PER_WHEEL_LINE: f64 = 40.0;

/// Шаг масштаба окна.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleStep {
    /// Ctrl+= — крупнее.
    Larger,
    /// Ctrl+- — мельче.
    Smaller,
    /// Ctrl+0 — вписать по высоте монитора.
    FitHeight,
}

/// Что означает клавиша для настольной сборки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// Кнопка телефона или поворот (решает переводчик клавиш приложения).
    Phone(DesktopKey),
    /// Масштаб окна.
    Window(ScaleStep),
    /// Ctrl+B — приложение в фон / вернуть. Сворачивание окна на Wayland приложение не видит (winit его не
    /// присылает), и это способ проверить уход и возврат поверхности руками.
    ToggleBackground,
}

/// Что означает нажатие клавиши `code` при состоянии Ctrl `ctrl`; `None` — клавиша не наша.
pub fn classify_key(code: KeyCode, ctrl: ButtonState) -> Option<KeyAction> {
    let phone = match code {
        KeyCode::PageUp => Some(DesktopKey::PageUp),
        KeyCode::PageDown => Some(DesktopKey::PageDown),
        KeyCode::ArrowUp => Some(DesktopKey::ArrowUp),
        KeyCode::ArrowDown => Some(DesktopKey::ArrowDown),
        KeyCode::ArrowLeft => Some(DesktopKey::ArrowLeft),
        KeyCode::ArrowRight => Some(DesktopKey::ArrowRight),
        _ => None,
    };
    if let Some(key) = phone {
        return Some(KeyAction::Phone(key));
    }
    // Команды окна — только с Ctrl: голые «=», «-», «0», «B» ничего не значат.
    if ctrl != ButtonState::Pressed {
        return None;
    }
    match code {
        KeyCode::Equal | KeyCode::NumpadAdd => Some(KeyAction::Window(ScaleStep::Larger)),
        KeyCode::Minus | KeyCode::NumpadSubtract => Some(KeyAction::Window(ScaleStep::Smaller)),
        KeyCode::Digit0 | KeyCode::Numpad0 => Some(KeyAction::Window(ScaleStep::FitHeight)),
        KeyCode::KeyB => Some(KeyAction::ToggleBackground),
        _ => None,
    }
}

/// Строки колеса из прокрутки winit; положительные — вверх (развести пальцы щипка).
pub fn wheel_lines(delta: MouseScrollDelta) -> f32 {
    match delta {
        MouseScrollDelta::LineDelta(_horizontal, vertical) => vertical,
        MouseScrollDelta::PixelDelta(position) => (position.y / TOUCHPAD_PIXELS_PER_WHEEL_LINE) as f32,
    }
}

/// Состояние кнопки из состояния winit.
pub fn button_state(state: ElementState) -> ButtonState {
    match state {
        ElementState::Pressed => ButtonState::Pressed,
        ElementState::Released => ButtonState::Released,
    }
}

#[cfg(test)]
#[path = "input_map_tests.rs"]
mod tests;
