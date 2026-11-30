//! Нижняя полоса: кнопки проигрывания, темп, ползунок кадров и скорость.
//!
//! # Перемотка ползунком
//! Пока ползунок тянут, движку ничего не шлётся: каждая перемотка сбрасывает память стадий и пересчитывает
//! кадр, а на каждый пиксель перетаскивания это было бы лавиной. `Seek` уходит **в момент отпускания**
//! (или сразу, если значение сменили с клавиатуры). Пока движок не дошёл до выбранного кадра, ползунок
//! стоит на выбранном, а не прыгает назад.

use egui::{ComboBox, Slider, Ui};

use crate::engine::api::EngineSnapshot;
use crate::playback::{LoopMode, PlayState, PlaybackCommand, Tempo};

use super::format::{frame_counter, playback_speed, tempo_label};
use super::state::UiState;
use super::view_math::RotationDirection;

/// Ширина, которую ползунок оставляет счётчику кадров справа, точки.
const COUNTER_RESERVED_WIDTH: f32 = 130.0;

/// Состояние ползунка кадров между кадрами окна.
#[derive(Debug, Default)]
pub(super) struct TransportState {
    /// Кадр, выбранный ползунком, пока движок до него не дошёл.
    pending_seek: Option<u64>,
    /// Тянули ли ползунок в прошлом кадре окна.
    was_dragging: bool,
}

/// Нужно ли отправить `Seek` после взаимодействия с ползунком: при отпускании или при смене без
/// перетаскивания (клавиатура). Пока тянут — нет.
pub(super) fn seek_to_send(changed: bool, dragged: bool, drag_stopped: bool, value: u64) -> Option<u64> {
    (drag_stopped || (changed && !dragged)).then_some(value)
}

/// Выбранный ползунком кадр, который ещё надо показывать: он остаётся, пока движок не дошёл до него и пока
/// проигрывание не пошло само (тогда ползунок следует за кадром).
fn settle_pending(pending: Option<u64>, shown: Option<u64>, playing: bool, dragging: bool) -> Option<u64> {
    match pending {
        Some(_) if dragging => pending,
        Some(target) if !playing && shown != Some(target) => Some(target),
        _ => None,
    }
}

/// Рисует полосу проигрывания.
pub(super) fn show(ui: &mut Ui, state: &mut UiState, snapshot: &EngineSnapshot, transport: &mut TransportState) {
    let playback = snapshot.playback;
    let play_state = playback.map(|report| report.state);
    let loop_mode = playback.map_or(LoopMode::Loop, |report| report.loop_mode);
    let tempo = playback.map_or(Tempo::REAL_TIME, |report| report.tempo);
    ui.add_enabled_ui(snapshot.series.is_some(), |ui| {
        buttons_row(ui, state, play_state, loop_mode, tempo);
        slider_row(ui, state, snapshot, transport);
    });
}

fn buttons_row(ui: &mut Ui, state: &mut UiState, play_state: Option<PlayState>, loop_mode: LoopMode, tempo: Tempo) {
    ui.horizontal(|ui| {
        if ui.button("⏮").on_hover_text("К первому кадру (Home)").clicked() {
            state.playback(PlaybackCommand::Seek(0));
        }
        if ui
            .button("|◀")
            .on_hover_text("Кадр назад (клавиша «стрелка влево»). Память стадий сбрасывается.")
            .clicked()
        {
            state.playback(PlaybackCommand::StepBackward);
        }
        let (play_label, play_hint) = match play_state {
            Some(PlayState::Playing) => ("⏸", "Пауза (пробел)"),
            _ => ("▶", "Играть (пробел)"),
        };
        if ui.button(play_label).on_hover_text(play_hint).clicked() {
            state.toggle_play(play_state);
        }
        if ui
            .button("▶|")
            .on_hover_text("Кадр вперёд (клавиша «стрелка вправо»)")
            .clicked()
        {
            state.playback(PlaybackCommand::StepForward);
        }
        let looping = loop_mode == LoopMode::Loop;
        if ui
            .selectable_label(looping, "🔁")
            .on_hover_text("Петля: в конце серии — на начало (с этим выключенным остановка на последнем кадре)")
            .clicked()
        {
            state.toggle_loop(loop_mode);
        }
        ui.separator();
        ui.label("Темп:");
        ComboBox::from_id_salt("tempo")
            .selected_text(tempo_label(tempo))
            .show_ui(ui, |ui| {
                for choice in Tempo::CHOICES {
                    if ui.selectable_label(choice == tempo, tempo_label(choice)).clicked() {
                        state.set_tempo(choice);
                    }
                }
            })
            .response
            .on_hover_text(
                "Доля скорости съёмки. Каждый кадр обрабатывается честно, поэтому быстрее, чем считает GPU, не будет.",
            );
        ui.separator();
        ui.label("Поворот:");
        if ui
            .button("⟲")
            .on_hover_text("Повернуть показ на 90° против часовой (Shift+R). Обработку кадра поворот не меняет.")
            .clicked()
        {
            state.rotate(RotationDirection::Counterclockwise);
        }
        if ui
            .button("⟳")
            .on_hover_text(
                "Повернуть показ на 90° по часовой (R). По умолчанию кадр повёрнут, как на экране телефона \
                 (ориентация сенсора).",
            )
            .clicked()
        {
            state.rotate(RotationDirection::Clockwise);
        }
    });
}

fn slider_row(ui: &mut Ui, state: &mut UiState, snapshot: &EngineSnapshot, transport: &mut TransportState) {
    let frame_count = snapshot.series.as_ref().map_or(0, |series| series.frames_written);
    let shown = snapshot.frame.as_ref().map(|frame| frame.index);
    let playing = snapshot
        .playback
        .is_some_and(|report| report.state == PlayState::Playing);
    transport.pending_seek = settle_pending(transport.pending_seek, shown, playing, transport.was_dragging);
    let mut value = transport.pending_seek.or(shown).unwrap_or(0);
    let last_frame = frame_count.saturating_sub(1);
    ui.horizontal(|ui| {
        ui.spacing_mut().slider_width = (ui.available_width() - COUNTER_RESERVED_WIDTH).max(120.0);
        let response = ui
            .add(
                Slider::new(&mut value, 0..=last_frame)
                    .show_value(false)
                    .trailing_fill(true),
            )
            .on_hover_text("Номер кадра. Перемотка выполняется, когда отпустили ползунок.");
        if response.changed() {
            transport.pending_seek = Some(value);
        }
        transport.was_dragging = response.dragged();
        if let Some(target) = seek_to_send(response.changed(), response.dragged(), response.drag_stopped(), value) {
            state.playback(PlaybackCommand::Seek(target));
        }
        ui.label(frame_counter(value, frame_count))
            .on_hover_text("Номер кадра среди записанных (с 1) и сколько их всего.");
    });
    let capture_fps = snapshot.series.as_ref().map_or(0.0, |series| series.capture_fps);
    ui.label(playback_speed(snapshot.playback.as_ref(), capture_fps))
        .on_hover_text(
            "Сколько кадров в секунду реально показано и какая это доля скорости съёмки. \
         Ниже 1× — стенд считает медленнее, чем снимал телефон.",
        );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_waits_for_release_but_keyboard_change_goes_at_once() {
        // Тянут: ничего не шлём.
        assert_eq!(seek_to_send(true, true, false, 40), None);
        // Отпустили: шлём итоговое значение.
        assert_eq!(seek_to_send(false, false, true, 42), Some(42));
        // Сменили стрелкой/клавишей без перетаскивания: шлём сразу.
        assert_eq!(seek_to_send(true, false, false, 7), Some(7));
        // Ничего не происходило.
        assert_eq!(seek_to_send(false, false, false, 7), None);
    }

    #[test]
    fn pending_seek_holds_until_engine_arrives_or_playback_starts() {
        assert_eq!(settle_pending(Some(40), Some(3), false, false), Some(40));
        assert_eq!(settle_pending(Some(40), Some(40), false, false), None);
        assert_eq!(settle_pending(Some(40), Some(3), true, false), None);
        // Пока тянут, выбор не теряется даже при игре.
        assert_eq!(settle_pending(Some(40), Some(3), true, true), Some(40));
        assert_eq!(settle_pending(None, Some(3), false, false), None);
    }
}
