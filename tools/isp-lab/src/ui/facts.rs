//! Нижняя информация: факты о кадре, проба под курсором, время сторон, ошибка и место для приборов.

use egui::{CollapsingHeader, Color32, RichText, Ui};

use crate::engine::api::EngineSnapshot;

use super::format::{frame_facts, gap_label, neutral_label, pass_line, probe_line, source_title, timing_line};
use super::stage_outcome_format::{COUNT_MAP_LEGEND, builtin_stage_title, stage_report_lines};
use super::state::UiState;

/// Цвет пропуска записи перед кадром.
const GAP_COLOR: Color32 = Color32::from_rgb(240, 160, 50);
/// Цвет ошибки движка.
const ERROR_COLOR: Color32 = Color32::from_rgb(235, 90, 80);
/// Цвет строк стадий (исходы кадра временного слоя).
const STAGE_COLOR: Color32 = Color32::from_rgb(150, 200, 240);
/// Показывает нижнюю информацию.
pub(super) fn show(ui: &mut Ui, state: &UiState, snapshot: &EngineSnapshot) {
    frame_section(ui, snapshot);
    if state.mode.shows_count_map() {
        ui.label(RichText::new(COUNT_MAP_LEGEND).weak());
    }
    stages_section(ui, snapshot);
    probe_section(ui, state, snapshot);
    timings_section(ui, snapshot);
    if let Some(error) = &snapshot.error {
        ui.label(RichText::new(error).color(ERROR_COLOR));
    }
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

/// Стадии наборов: что сделали с последним кадром (сложен, начат заново и почему) и сколько кадров в памяти.
fn stages_section(ui: &mut Ui, snapshot: &EngineSnapshot) {
    for line in stage_report_lines(snapshot, builtin_stage_title) {
        ui.label(RichText::new(line).color(STAGE_COLOR)).on_hover_text(
            "Что временная стадия сделала с последним кадром: сложила его с памятью прошлых кадров или начала память \
             заново (и почему: перемотка, движение не известно, нет модели шума). «В памяти» — сколько кадров \
             подряд вошло в память с её начала.",
        );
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
