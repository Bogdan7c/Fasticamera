//! Нижняя информация: факты о кадре, проба под курсором, время сторон, ошибка и место для приборов.

use egui::{CollapsingHeader, Color32, RichText, Ui};

use crate::engine::api::EngineSnapshot;

use super::format::{frame_facts, gap_label, neutral_label, pass_line, probe_line, source_title, timing_line};
use super::state::UiState;

/// Цвет пропуска записи перед кадром.
const GAP_COLOR: Color32 = Color32::from_rgb(240, 160, 50);
/// Цвет ошибки движка.
const ERROR_COLOR: Color32 = Color32::from_rgb(235, 90, 80);
/// Подпись места под приборы (появятся отдельным шагом).
const SCOPES_PLACEHOLDER: &str = "Приборы — подключаются отдельным шагом";
/// Высота места под приборы, точки.
const SCOPES_HEIGHT: f32 = 48.0;

/// Показывает нижнюю информацию.
pub(super) fn show(ui: &mut Ui, state: &UiState, snapshot: &EngineSnapshot) {
    frame_section(ui, snapshot);
    probe_section(ui, state, snapshot);
    timings_section(ui, snapshot);
    if let Some(error) = &snapshot.error {
        ui.label(RichText::new(error).color(ERROR_COLOR));
    }
    scopes_slot(ui);
}

fn frame_section(ui: &mut Ui, snapshot: &EngineSnapshot) {
    let Some(frame) = &snapshot.frame else {
        ui.label(RichText::new("кадр ещё не обработан").weak());
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(frame_facts(frame));
        ui.label("·");
        ui.label(neutral_label(frame.neutral))
            .on_hover_text("Откуда взято белое для этого кадра: подсказки телефона или профиль камеры.");
    });
    if let Some(gap) = &frame.gap_before {
        ui.label(RichText::new(gap_label(gap)).color(GAP_COLOR));
    }
}

fn probe_section(ui: &mut Ui, state: &UiState, snapshot: &EngineSnapshot) {
    match &snapshot.probe {
        Some(probe) => {
            ui.label(probe_line(probe, state.mode.side_labels())).on_hover_text(
                "Пиксель кадра под курсором, код RAW из файла серии и цвет на выходе каждой стороны (коды 0–255 после OETF).",
            );
        }
        None => {
            ui.label(RichText::new("наведите курсор на кадр: покажу пиксель, RAW и цвет").weak());
        }
    }
}

fn timings_section(ui: &mut Ui, snapshot: &EngineSnapshot) {
    for timing in &snapshot.timings {
        CollapsingHeader::new(timing_line(timing))
            .id_salt(("timing", source_title(timing.source)))
            .show(ui, |ui| {
                for (label, milliseconds) in &timing.passes {
                    ui.label(pass_line(label, *milliseconds));
                }
            });
    }
}

/// Место под приборы: раскладка уже учитывает его, чтобы позже приборы встали без перестройки окна.
fn scopes_slot(ui: &mut Ui) {
    ui.separator();
    ui.allocate_ui(egui::vec2(ui.available_width(), SCOPES_HEIGHT), |ui| {
        ui.centered_and_justified(|ui| {
            ui.label(RichText::new(SCOPES_PLACEHOLDER).weak());
        });
    });
}
