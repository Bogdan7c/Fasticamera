//! Панель мер шумодава: запуск, ход работы и таблица по зонам яркости.
//!
//! Панель только рисует: числа и подписи делает `measures_format`, решения (что отправить движку) принимает
//! [`UiState`]. Расчёт — фоновая работа движка; пока она идёт, видна полоса хода и кнопка «Отмена».

use egui::{Color32, Grid, ProgressBar, RichText, Ui};

use crate::engine::api::EngineSnapshot;
use crate::engine::measure_api::MeasuresState;
use denoise_metrics::Zone;

use super::format::plural;
use super::measures_format::{
    can_start, conditions_line, measure_lines, progress_fraction, progress_text, state_text, zone_header,
};
use super::state::UiState;

/// Цвет сообщения о прерванной или неудавшейся работе.
const PROBLEM_COLOR: Color32 = Color32::from_rgb(240, 160, 50);

/// Показывает панель мер.
pub(super) fn show(ui: &mut Ui, state: &mut UiState, snapshot: &EngineSnapshot) {
    let running = matches!(snapshot.measures, MeasuresState::Running(_));
    ui.horizontal(|ui| {
        let can_start = can_start(snapshot.series.as_ref()) && !running;
        if ui
            .add_enabled(can_start, egui::Button::new("Посчитать меры"))
            .on_hover_text(
                "Меры по текущей серии (лучше штативной) и набору A: эталон «чистого кадра» — среднее кадров, \
                 которые не меряем, потом измеряемые кадры по порядку через стадии набора A.",
            )
            .clicked()
        {
            state.start_measures();
        }
        if running
            && ui
                .button("Отмена")
                .on_hover_text("Прервать расчёт: таблицы не будет.")
                .clicked()
        {
            state.cancel_measures();
        }
        ui.label("Мерить первых кадров:");
        ui.add_enabled(
            !running,
            egui::DragValue::new(&mut state.measured_frames)
                .range(0..=u64::MAX)
                .custom_formatter(|value, _| {
                    if value == 0.0 {
                        "половина серии".to_owned()
                    } else {
                        format!("{value:.0} {}", plural(value as u64, "кадр", "кадра", "кадров"))
                    }
                }),
        )
        .on_hover_text(
            "Сколько первых кадров серии мерить; остальные идут в эталон. «Половина серии» — поровну. \
             Нужно не меньше двух кадров в каждой части.",
        );
        ui.label("В эталон:");
        ui.add_enabled(
            !running,
            egui::DragValue::new(&mut state.reference_frames)
                .range(0..=u64::MAX)
                .custom_formatter(|value, _| {
                    if value == 0.0 {
                        "все остальные".to_owned()
                    } else {
                        format!("{value:.0} {}", plural(value as u64, "кадр", "кадра", "кадров"))
                    }
                }),
        )
        .on_hover_text(
            "Сколько кадров взять в эталон из оставшихся. У длинной серии полного кадра 12 Мп ограничьте: \
             каждый кадр эталона — работа ISP и чтение с GPU. Не меньше двух; чем больше, тем чище эталон.",
        );
    });
    if let MeasuresState::Running(progress) = &snapshot.measures {
        ui.add(ProgressBar::new(progress_fraction(*progress)).text(progress_text(*progress)));
    }
    match &snapshot.measures {
        MeasuresState::Finished(table) => {
            ui.label(conditions_line(table));
            table_grid(ui, table);
        }
        other => {
            if let Some(text) = state_text(other).filter(|_| !running) {
                ui.label(RichText::new(text).color(PROBLEM_COLOR));
            } else if matches!(other, MeasuresState::Idle) {
                ui.label(RichText::new("меры не посчитаны").weak());
            }
        }
    }
}

/// Таблица: строки — меры, столбцы — зоны яркости.
fn table_grid(ui: &mut Ui, table: &crate::engine::measure_api::MeasureTable) {
    Grid::new("measures_grid").striped(true).num_columns(5).show(ui, |ui| {
        ui.label("");
        for zone in Zone::ALL {
            ui.label(RichText::new(zone_header(table, zone)).strong());
        }
        ui.end_row();
        for line in measure_lines(table) {
            ui.label(line.label).on_hover_text(line.hint);
            for cell in &line.cells {
                ui.label(cell).on_hover_text(line.hint);
            }
            ui.end_row();
        }
    });
}
