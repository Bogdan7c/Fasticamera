//! Вкладка «Совмещение»: состояние и таблица чисел. Только рисует: тексты делает `alignment_format`.

use egui::{Color32, Grid, RichText, Ui};

use crate::engine::api::EngineSnapshot;

use super::alignment_format::{StatusTone, alignment_text, waiting_text};

/// Цвет состояния «ответ получен».
const FINE_COLOR: Color32 = Color32::from_rgb(110, 200, 120);
/// Цвет состояния «ответа нет».
const PROBLEM_COLOR: Color32 = Color32::from_rgb(240, 160, 50);

/// Показывает вкладку.
pub(super) fn show(ui: &mut Ui, snapshot: &EngineSnapshot) {
    let Some(report) = &snapshot.alignment else {
        ui.label(RichText::new(waiting_text()).weak());
        return;
    };
    let text = alignment_text(report);
    let status = RichText::new(&text.status);
    ui.label(match text.tone {
        StatusTone::Fine => status.color(FINE_COLOR),
        StatusTone::Problem => status.color(PROBLEM_COLOR),
        StatusTone::Neutral => status,
    });
    Grid::new("alignment_grid").striped(true).num_columns(2).show(ui, |ui| {
        for row in &text.rows {
            ui.label(row.label).on_hover_text(row.hint);
            ui.label(&row.value).on_hover_text(row.hint);
            ui.end_row();
        }
    });
}
