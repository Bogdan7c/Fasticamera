//! Правая панель: серия, путь ISP, сравнение, наборы A и B, файлы наборов, различия, память стадий.
//!
//! Панель только рисует и передаёт выбор состоянию ([`UiState`]); решения (что отправить движку) — его.

use egui::{CollapsingHeader, Color32, ComboBox, RichText, ScrollArea, TextEdit, Ui};

use crate::catalog::SeriesEntry;
use crate::engine::api::{EngineSnapshot, IspPath, LabDemosaic, SettingsSlot, SideSource};
use crate::removed_gain::{MAX_REMOVED_GAIN, MIN_REMOVED_GAIN};

use super::comparison_mode::ComparisonMode;
use super::format::{memory_line, series_lines};
use super::knobs::stage_editor;
use super::state::{CatalogState, Notice, UiState};

/// Начальная ширина правой панели, точки.
const PANEL_DEFAULT_WIDTH: f32 = 400.0;
/// Цвет ошибок.
const ERROR_COLOR: Color32 = Color32::from_rgb(235, 90, 80);
/// Подпись пункта списка серий, пока ничего не выбрано.
const NO_SERIES_SELECTED: &str = "— выберите серию —";

/// Показывает правую панель.
pub(super) fn show(ui: &mut Ui, state: &mut UiState, snapshot: &EngineSnapshot) {
    egui::Panel::right("controls")
        .resizable(true)
        .default_size(PANEL_DEFAULT_WIDTH)
        .show(ui, |ui| {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                series_section(ui, state, snapshot);
                path_section(ui, state);
                comparison_section(ui, state);
                let stages_apply = state.path == IspPath::Quality;
                ui.add_enabled_ui(stages_apply, |ui| {
                    set_section(ui, state, snapshot, SettingsSlot::A);
                    set_section(ui, state, snapshot, SettingsSlot::B);
                });
                files_section(ui, state);
                differences_section(ui, state);
                memory_section(ui, state);
            });
        });
}

fn error_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(ERROR_COLOR));
}

// ---- Серия ----

fn series_section(ui: &mut Ui, state: &mut UiState, snapshot: &EngineSnapshot) {
    ui.heading("Серия");
    let mut chosen = None;
    let mut refresh = false;
    ui.horizontal(|ui| {
        let selected_text = selected_series_label(state);
        ComboBox::from_id_salt("series")
            .width((ui.available_width() - 40.0).max(120.0))
            .selected_text(selected_text)
            .show_ui(ui, |ui| list_series(ui, state, &mut chosen));
        refresh = ui
            .button("↻")
            .on_hover_text("Перечитать каталог серий (после новой съёмки и переноса с телефона)")
            .clicked();
    });
    if refresh {
        state.refresh_catalog();
    }
    if let Some(directory) = chosen {
        state.open_series(directory);
    }
    if let CatalogState::Failed(message) = &state.catalog {
        error_label(ui, message);
    }
    match &snapshot.series {
        Some(series) => {
            for line in series_lines(series) {
                ui.label(line);
            }
        }
        None => {
            ui.label(RichText::new("серия не открыта").weak());
        }
    }
    ui.separator();
}

/// Подпись выбранной серии в закрытом списке.
fn selected_series_label(state: &UiState) -> String {
    let (CatalogState::Loaded(catalog), Some(selected)) = (&state.catalog, &state.selected_series) else {
        return NO_SERIES_SELECTED.to_owned();
    };
    catalog
        .series
        .iter()
        .find(|entry| &entry.directory == selected)
        .map_or_else(|| selected.display().to_string(), SeriesEntry::label)
}

/// Пункты списка: читаемые серии выбираются, нечитаемые — серые, причина в подсказке.
fn list_series(ui: &mut Ui, state: &UiState, chosen: &mut Option<std::path::PathBuf>) {
    let CatalogState::Loaded(catalog) = &state.catalog else {
        ui.label(RichText::new("каталог серий не прочитан").weak());
        return;
    };
    if catalog.series.is_empty() && catalog.unreadable.is_empty() {
        ui.label(RichText::new("серий нет").weak());
    }
    for entry in &catalog.series {
        let is_selected = state.selected_series.as_ref() == Some(&entry.directory);
        if ui.selectable_label(is_selected, entry.label()).clicked() {
            *chosen = Some(entry.directory.clone());
        }
    }
    for broken in &catalog.unreadable {
        let name = broken.directory.file_name().map_or_else(
            || broken.directory.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        ui.label(RichText::new(format!("{name} (не читается)")).weak())
            .on_hover_text(&broken.reason);
    }
}

// ---- Путь ISP и сравнение ----

fn path_section(ui: &mut Ui, state: &mut UiState) {
    ui.heading("Путь ISP");
    let mut path = state.path;
    ui.radio_value(&mut path, IspPath::Quality, "Качество (как снимок)")
        .on_hover_text("Качественный путь продукта: сюда встают стадии стенда (шумодав и другие).");
    ui.radio_value(&mut path, IspPath::Viewfinder, "Видоискатель (как покажет телефон)")
        .on_hover_text(
            "«До» (продукт) — слитый проход видоискателя как есть. Наборы A и B — видоискатель, читающий плоскость \
             мозаики после стадий набора: так шумодав виден таким, каким его покажет видоискатель. Картинка вдвое \
             меньше по каждой стороне (ячейка 2×2 мозаики — один пиксель).",
        );
    state.set_path(path);
    if state.path == IspPath::Viewfinder {
        ui.label(
            RichText::new(
                "Наборы — видоискатель из плоскости со стадиями; виды «что убрано», «Совмещение» и «Сложилось \
                 кадров» здесь показывают продукт.",
            )
            .italics(),
        );
    }
    ui.separator();
}

fn comparison_section(ui: &mut Ui, state: &mut UiState) {
    ui.heading("Сравнение");
    let mut mode = state.mode;
    for candidate in ComparisonMode::ALL {
        ui.radio_value(&mut mode, candidate, candidate.title())
            .on_hover_text(candidate.hint());
    }
    state.set_mode(mode);
    if state.mode.shows_difference_gain() {
        removed_gain_row(ui, state);
    }
    ui.separator();
}

/// Ручка усиления вида «что убрано».
fn removed_gain_row(ui: &mut Ui, state: &mut UiState) {
    let mut factor = state.removed_gain.factor();
    ui.horizontal(|ui| {
        ui.label("Усиление:");
        ui.add(
            egui::Slider::new(&mut factor, MIN_REMOVED_GAIN..=MAX_REMOVED_GAIN)
                .logarithmic(true)
                .prefix("×"),
        )
        .on_hover_text(
            "Во сколько раз усилить разность: «до − после» у вида «что убрано» (контуры и фактура в нём — шумодав ест \
             детали, ровная «каша» — убирает шум) и «текущий − прошлый» у вида «Совмещение» (контуры — там, где \
             совмещение не попало).",
        );
    });
    state.set_removed_gain(factor);
}

// ---- Наборы A и B ----

fn set_section(ui: &mut Ui, state: &mut UiState, snapshot: &EngineSnapshot, slot: SettingsSlot) {
    let (title, salt, source) = match slot {
        SettingsSlot::A => ("Набор A", "set_a", SideSource::SetA),
        SettingsSlot::B => ("Набор B", "set_b", SideSource::SetB),
    };
    let in_use = slot == SettingsSlot::A || state.mode.uses_set_b();
    // Набор B свёрнут, пока режим сравнения его не использует; разворачивается вместе с режимом.
    let header_text = if in_use {
        title.to_owned()
    } else {
        format!("{title} (сейчас не участвует в сравнении)")
    };
    let open = if in_use { Some(true) } else { None };
    CollapsingHeader::new(RichText::new(header_text).heading())
        .id_salt((salt, in_use))
        .default_open(in_use)
        .open(open)
        .show(ui, |ui| {
            let mut chosen_demosaic = state.demosaic(slot);
            ui.horizontal(|ui| {
                ui.label("Демозаик:");
                ComboBox::from_id_salt((salt, "demosaic"))
                    .selected_text(chosen_demosaic.label())
                    .show_ui(ui, |ui| {
                        for candidate in LabDemosaic::ALL {
                            ui.selectable_value(&mut chosen_demosaic, candidate, candidate.label());
                        }
                    });
            });
            state.set_demosaic(slot, chosen_demosaic);
            let edits = stage_editor(ui, salt, state.settings(slot));
            for edit in edits {
                state.edit_settings(slot, edit);
            }
            memory_lines(ui, state, snapshot, slot, source);
        });
}

/// Память стадий этого набора («Эхо: 12 кадров в памяти»).
fn memory_lines(ui: &mut Ui, state: &UiState, snapshot: &EngineSnapshot, slot: SettingsSlot, source: SideSource) {
    for (entry_source, stage_id, memory) in &snapshot.memory {
        if *entry_source != source {
            continue;
        }
        let title = state
            .settings(slot)
            .stage(*stage_id)
            .map_or(stage_id.0, |stage| stage.descriptor().title);
        if let Some(line) = memory_line(title, *memory) {
            ui.label(RichText::new(line).weak());
        }
    }
}

// ---- Файлы наборов ----

fn files_section(ui: &mut Ui, state: &mut UiState) {
    ui.separator();
    ui.heading("Наборы (файлы)");
    ui.horizontal(|ui| {
        ui.label("Имя файла:");
        ui.add(TextEdit::singleline(&mut state.file_name).hint_text("например, echo-слабое"))
            .on_hover_text("Имя файла набора в каталоге наборов; .json добавится само.");
    });
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Сохранить A")
            .on_hover_text("Записать набор A в файл с этим именем.")
            .clicked()
        {
            state.save_set_a();
        }
        if ui
            .button("Загрузить в A")
            .on_hover_text("Прочитать файл в набор A.")
            .clicked()
        {
            state.load_into(SettingsSlot::A);
        }
        if ui
            .button("Загрузить в B")
            .on_hover_text("Прочитать файл в набор B.")
            .clicked()
        {
            state.load_into(SettingsSlot::B);
        }
        if ui
            .button("B = A")
            .on_hover_text("Скопировать набор A в набор B.")
            .clicked()
        {
            state.copy_a_to_b();
        }
    });
    ui.horizontal(|ui| {
        let mut picked = None;
        ComboBox::from_id_salt("settings_files")
            .selected_text("файлы в каталоге")
            .show_ui(ui, |ui| {
                for name in &state.files {
                    if ui.selectable_label(*name == state.file_name, name).clicked() {
                        picked = Some(name.clone());
                    }
                }
                if state.files.is_empty() {
                    ui.label(RichText::new("файлов пока нет").weak());
                }
            });
        if let Some(name) = picked {
            state.file_name = name;
        }
        if ui.button("↻").on_hover_text("Перечитать список файлов").clicked() {
            state.refresh_files();
        }
    });
    match &state.notice {
        Some(Notice::Error(text)) => error_label(ui, text),
        Some(Notice::Info(text)) => {
            ui.label(text);
        }
        None => {}
    }
}

// ---- Различия и память ----

fn differences_section(ui: &mut Ui, state: &UiState) {
    ui.separator();
    ui.heading("Различия A ↔ B");
    let lines = state.difference_lines();
    if lines.is_empty() {
        ui.label(RichText::new("наборы одинаковы").weak());
    }
    for line in lines {
        ui.label(line);
    }
}

fn memory_section(ui: &mut Ui, state: &mut UiState) {
    ui.separator();
    if ui
        .button("Сбросить память стадий")
        .on_hover_text("Очистить память прошлых кадров у стадий обоих наборов: следующий кадр начнёт её заново.")
        .clicked()
    {
        state.reset_memory();
    }
}
