//! Горячие клавиши окна: пробел, стрелки, Home, F и цифры. Выбор действия по клавише и его применение к
//! состоянию — отдельно от egui, чтобы проверять без окна.

use egui::{Context, Key, Modifiers};

use crate::engine::api::EngineSnapshot;
use crate::playback::{PlayState, PlaybackCommand};
use crate::view::Zoom;

use super::state::UiState;
use super::view_math::RotationDirection;

/// Что делает клавиша.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyAction {
    /// Играть или пауза.
    TogglePlay,
    /// Кадр назад.
    StepBackward,
    /// Кадр вперёд.
    StepForward,
    /// К первому кадру.
    SeekStart,
    /// Вписать кадр.
    Fit,
    /// Увеличение в процентах.
    ZoomPercent(u32),
    /// Повернуть показ на 90°.
    Rotate(RotationDirection),
}

/// Клавиши окна (с модификаторами) и их действия (порядок — порядок опроса).
pub(super) const KEY_BINDINGS: [(Modifiers, Key, KeyAction); 11] = [
    (Modifiers::NONE, Key::Space, KeyAction::TogglePlay),
    (Modifiers::NONE, Key::ArrowLeft, KeyAction::StepBackward),
    (Modifiers::NONE, Key::ArrowRight, KeyAction::StepForward),
    (Modifiers::NONE, Key::Home, KeyAction::SeekStart),
    (Modifiers::NONE, Key::F, KeyAction::Fit),
    (Modifiers::NONE, Key::Num1, KeyAction::ZoomPercent(100)),
    (Modifiers::NONE, Key::Num2, KeyAction::ZoomPercent(200)),
    (Modifiers::NONE, Key::Num3, KeyAction::ZoomPercent(400)),
    (Modifiers::NONE, Key::Num4, KeyAction::ZoomPercent(800)),
    (Modifiers::NONE, Key::R, KeyAction::Rotate(RotationDirection::Clockwise)),
    (
        Modifiers::SHIFT,
        Key::R,
        KeyAction::Rotate(RotationDirection::Counterclockwise),
    ),
];

/// Применяет действие клавиши к состоянию. `play_state` — как сейчас идёт проигрывание по снимку движка.
pub(super) fn apply_key_action(state: &mut UiState, action: KeyAction, play_state: Option<PlayState>) {
    let cursor = state.hover_pixel();
    match action {
        KeyAction::TogglePlay => state.toggle_play(play_state),
        KeyAction::StepBackward => state.playback(PlaybackCommand::StepBackward),
        KeyAction::StepForward => state.playback(PlaybackCommand::StepForward),
        KeyAction::SeekStart => state.playback(PlaybackCommand::Seek(0)),
        KeyAction::Fit => state.set_zoom(Zoom::Fit, cursor),
        KeyAction::ZoomPercent(percent) => state.set_zoom(Zoom::percent(percent), cursor),
        KeyAction::Rotate(direction) => state.rotate(direction),
    }
}

/// Опрашивает клавиши кадра. Пока egui ждёт ввод в текстовое поле (имя файла), клавиши принадлежат полю.
/// Нажатие забирается (`consume_key`), чтобы пробел не нажал заодно кнопку, а стрелки — ползунок.
pub(super) fn handle_keys(ctx: &Context, state: &mut UiState, snapshot: &EngineSnapshot) {
    if ctx.egui_wants_keyboard_input() {
        return;
    }
    let play_state = snapshot.playback.map(|report| report.state);
    for (modifiers, key, action) in KEY_BINDINGS {
        if ctx.input_mut(|input| input.consume_key(modifiers, key)) {
            apply_key_action(state, action, play_state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::api::EngineCommand;

    fn fresh_state(label: &str) -> UiState {
        let root = std::env::temp_dir().join(format!("isp-lab-keys-{label}-{}", std::process::id()));
        let mut state = UiState::new(root.join("series"), root.join("sets"));
        state.drain_commands();
        state
    }

    #[test]
    fn every_key_has_exactly_one_action() {
        for (position, (modifiers, key, _)) in KEY_BINDINGS.iter().enumerate() {
            assert!(
                KEY_BINDINGS[..position]
                    .iter()
                    .all(|(earlier_modifiers, earlier, _)| (earlier_modifiers, earlier) != (modifiers, key)),
                "клавиша {modifiers:?}+{key:?} назначена дважды"
            );
        }
    }

    #[test]
    fn transport_keys_send_the_matching_playback_commands() {
        let mut state = fresh_state("transport");
        apply_key_action(&mut state, KeyAction::TogglePlay, Some(PlayState::Paused));
        apply_key_action(&mut state, KeyAction::TogglePlay, Some(PlayState::Playing));
        apply_key_action(&mut state, KeyAction::StepForward, None);
        apply_key_action(&mut state, KeyAction::StepBackward, None);
        apply_key_action(&mut state, KeyAction::SeekStart, None);
        let commands = state.drain_commands();
        assert!(matches!(commands[0], EngineCommand::Playback(PlaybackCommand::Play)));
        assert!(matches!(commands[1], EngineCommand::Playback(PlaybackCommand::Pause)));
        assert!(matches!(
            commands[2],
            EngineCommand::Playback(PlaybackCommand::StepForward)
        ));
        assert!(matches!(
            commands[3],
            EngineCommand::Playback(PlaybackCommand::StepBackward)
        ));
        assert!(matches!(commands[4], EngineCommand::Playback(PlaybackCommand::Seek(0))));
        assert_eq!(commands.len(), 5);
    }

    #[test]
    fn zoom_keys_without_a_series_change_nothing() {
        let mut state = fresh_state("zoom");
        apply_key_action(&mut state, KeyAction::ZoomPercent(400), None);
        apply_key_action(&mut state, KeyAction::Fit, None);
        assert!(state.drain_commands().is_empty());
    }
}
