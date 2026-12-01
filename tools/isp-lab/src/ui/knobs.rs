//! Виджеты редактора набора: стадии с галочками, числовые ручки с ползунками и ручки-выборы списком.
//!
//! Виджеты ничего не применяют сами: они читают набор и возвращают список правок ([`StageEdit`]); применяет
//! их [`super::state::UiState`]. Ползунок рисуется по позиции 0…1, а число — через раскладку ручки
//! ([`super::knob_scale`]): логарифмические ручки ведут себя одинаково при перетаскивании и при вводе числа.

use egui::{ComboBox, Slider, SliderClamping, Ui};
use lab_stages::{ChoiceKnobSpec, KnobSpec, SettingsSet, StageActivity, StageKnob, StageSettings};

use super::format::{choice_title, decimal_trimmed, knob_value_text, stage_input_label};
use super::knob_scale::{position_from_value, value_from_position};
use super::settings_edit::StageEdit;

/// Минимальная ширина ползунка, точки.
const MIN_SLIDER_WIDTH: f32 = 60.0;
/// Сколько места справа от ползунка занимает поле числа, точки.
const SLIDER_VALUE_FIELD_WIDTH: f32 = 90.0;

/// Редактор всех стадий набора в порядке цепочки. `id_salt` отличает редакторы A и B друг от друга.
pub(super) fn stage_editor(ui: &mut Ui, id_salt: &str, settings: &SettingsSet) -> Vec<StageEdit> {
    let mut edits = Vec::new();
    for stage in settings.stages() {
        ui.push_id((id_salt, stage.descriptor().id.0), |ui| {
            stage_block(ui, stage, &mut edits);
        });
        ui.add_space(4.0);
    }
    edits
}

/// Одна стадия: галочка «включена», сброс ручек и сами ручки.
fn stage_block(ui: &mut Ui, stage: &StageSettings, edits: &mut Vec<StageEdit>) {
    let descriptor = stage.descriptor();
    ui.horizontal(|ui| {
        let mut enabled = stage.activity() == StageActivity::Enabled;
        let checkbox = ui.checkbox(&mut enabled, descriptor.title);
        checkbox.on_hover_text(stage_hint(stage));
        if enabled != (stage.activity() == StageActivity::Enabled) {
            edits.push(StageEdit::Activity {
                stage: descriptor.id,
                activity: if enabled {
                    StageActivity::Enabled
                } else {
                    StageActivity::Disabled
                },
            });
        }
        if !descriptor.knobs.is_empty()
            && ui
                .small_button("↻ стадия")
                .on_hover_text("Вернуть все ручки этой стадии к значениям по умолчанию (включённость не меняется)")
                .clicked()
        {
            edits.push(StageEdit::ResetStage { stage: descriptor.id });
        }
    });
    for knob in descriptor.knobs {
        match knob {
            StageKnob::Number(spec) => {
                let current = stage.knobs().value(spec.id).map_or(spec.default, |value| value.get());
                knob_row(ui, descriptor.id, spec, current, edits);
            }
            StageKnob::Choice(spec) => {
                let current = stage.knobs().choice(spec.id).unwrap_or(spec.default);
                choice_row(ui, descriptor.id, spec, current, edits);
            }
        }
    }
}

/// Подсказка к стадии: что делает и что берёт на вход.
fn stage_hint(stage: &StageSettings) -> String {
    let descriptor = stage.descriptor();
    if descriptor.inputs.is_empty() {
        return descriptor.hint.to_owned();
    }
    let inputs: Vec<&str> = descriptor.inputs.iter().copied().map(stage_input_label).collect();
    format!("{}\n\nВходы сверх мозаики: {}.", descriptor.hint, inputs.join(", "))
}

/// Подсказка к ручке: смысл, единица, диапазон и умолчание.
fn knob_hint(spec: &KnobSpec) -> String {
    format!(
        "{}\n\nЕдиница: {}. Диапазон: {} … {}. По умолчанию: {}.\nДвойной щелчок по ползунку — вернуть умолчание.",
        spec.hint,
        spec.unit.label(),
        decimal_trimmed(spec.min, 3),
        decimal_trimmed(spec.max, 3),
        decimal_trimmed(spec.default, 3),
    )
}

/// Одна ручка: подпись с единицей, кнопка сброса и ползунок.
fn knob_row(ui: &mut Ui, stage: lab_stages::StageId, spec: &KnobSpec, current: f64, edits: &mut Vec<StageEdit>) {
    ui.horizontal(|ui| {
        ui.label(format!("{}, {}", spec.title, spec.unit.label()))
            .on_hover_text(knob_hint(spec));
        if ui
            .small_button("↻")
            .on_hover_text(format!(
                "Вернуть ручку к умолчанию: {}",
                knob_value_text(spec, spec.default)
            ))
            .clicked()
        {
            edits.push(StageEdit::ResetKnob { stage, knob: spec.id });
        }
    });
    ui.spacing_mut().slider_width = (ui.available_width() - SLIDER_VALUE_FIELD_WIDTH).max(MIN_SLIDER_WIDTH);
    let mut position = position_from_value(spec, current);
    let slider = Slider::new(&mut position, 0.0..=1.0)
        .clamping(SliderClamping::Always)
        .smart_aim(false)
        .custom_formatter(|slider_position, _| decimal_trimmed(value_from_position(spec, slider_position), 3))
        .custom_parser(|typed| {
            typed
                .trim()
                .replace(',', ".")
                .parse::<f64>()
                .ok()
                .map(|value| position_from_value(spec, value))
        });
    let response = ui.add(slider).on_hover_text(knob_hint(spec));
    if response.double_clicked() {
        edits.push(StageEdit::ResetKnob { stage, knob: spec.id });
    } else if response.changed() {
        edits.push(StageEdit::Knob {
            stage,
            knob: spec.id,
            value: value_from_position(spec, position),
        });
    }
}

/// Подсказка к ручке-выбору: смысл и что значит каждая возможность.
fn choice_hint(spec: &ChoiceKnobSpec) -> String {
    let options: Vec<String> = spec
        .options
        .iter()
        .map(|option| format!("• {} — {}", option.title, option.hint))
        .collect();
    format!(
        "{}\n\n{}\nПо умолчанию: {}.",
        spec.hint,
        options.join("\n"),
        choice_title(spec, spec.default)
    )
}

/// Одна ручка-выбор: подпись, кнопка сброса и список возможностей.
fn choice_row(
    ui: &mut Ui,
    stage: lab_stages::StageId,
    spec: &ChoiceKnobSpec,
    current: lab_stages::ChoiceId,
    edits: &mut Vec<StageEdit>,
) {
    ui.horizontal(|ui| {
        ui.label(spec.title).on_hover_text(choice_hint(spec));
        if ui
            .small_button("↻")
            .on_hover_text(format!("Вернуть к умолчанию: {}", choice_title(spec, spec.default)))
            .clicked()
        {
            edits.push(StageEdit::ResetKnob { stage, knob: spec.id });
        }
    });
    let mut chosen = current;
    ComboBox::from_id_salt(spec.id.0)
        .selected_text(choice_title(spec, current))
        .show_ui(ui, |ui| {
            for option in spec.options {
                ui.selectable_value(&mut chosen, option.id, option.title)
                    .on_hover_text(option.hint);
            }
        })
        .response
        .on_hover_text(choice_hint(spec));
    if chosen != current {
        edits.push(StageEdit::Choice {
            stage,
            knob: spec.id,
            option: chosen,
        });
    }
}
