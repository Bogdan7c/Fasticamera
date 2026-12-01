//! Правки набора настроек из окна: что именно пользователь изменил и как это применяется к [`SettingsSet`].
//!
//! Виджеты ручек только описывают правку ([`StageEdit`]); применяет её [`apply_edit`]. Так рисование не знает,
//! как устроен набор, а применение проверяется тестами без окна.

use lab_stages::{ChoiceId, KnobId, SettingsError, SettingsSet, StageActivity, StageId, StageKnobValue};

/// Одна правка набора.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum StageEdit {
    /// Включить или выключить стадию.
    Activity {
        /// Стадия.
        stage: StageId,
        /// Новая включённость.
        activity: StageActivity,
    },
    /// Поставить числовую ручку в значение.
    Knob {
        /// Стадия.
        stage: StageId,
        /// Ручка.
        knob: KnobId,
        /// Новое значение.
        value: f64,
    },
    /// Выбрать возможность ручки-выбора.
    Choice {
        /// Стадия.
        stage: StageId,
        /// Ручка.
        knob: KnobId,
        /// Выбранная возможность.
        option: ChoiceId,
    },
    /// Вернуть одну ручку к умолчанию.
    ResetKnob {
        /// Стадия.
        stage: StageId,
        /// Ручка.
        knob: KnobId,
    },
    /// Вернуть к умолчанию все ручки стадии.
    ResetStage {
        /// Стадия.
        stage: StageId,
    },
}

/// Применяет правку. `Ok(true)` — набор изменился (его нужно отправить движку), `Ok(false)` — правка ничего
/// не изменила (то же значение), отправлять нечего.
pub(super) fn apply_edit(settings: &mut SettingsSet, edit: StageEdit) -> Result<bool, SettingsError> {
    let before = settings.clone();
    match edit {
        StageEdit::Activity { stage, activity } => settings.set_activity(stage, activity)?,
        StageEdit::Knob { stage, knob, value } => {
            settings.set_knob(stage, knob, value)?;
        }
        StageEdit::Choice { stage, knob, option } => {
            settings.set_choice(stage, knob, option.0)?;
        }
        StageEdit::ResetKnob { stage, knob } => match knob_default(settings, stage, knob)? {
            StageKnobValue::Number(default) => {
                settings.set_knob(stage, knob, default.get())?;
            }
            StageKnobValue::Choice(default) => {
                settings.set_choice(stage, knob, default.0)?;
            }
        },
        StageEdit::ResetStage { stage } => settings.reset_knobs(stage)?,
    }
    Ok(*settings != before)
}

/// Умолчание ручки по описанию стадии набора.
fn knob_default(settings: &SettingsSet, stage: StageId, knob: KnobId) -> Result<StageKnobValue, SettingsError> {
    let unknown_stage = || SettingsError::UnknownStage {
        stage: stage.0.to_owned(),
    };
    let descriptor = settings.stage(stage).ok_or_else(unknown_stage)?.descriptor();
    descriptor
        .knob(knob.0)
        .map(|spec| spec.default_value())
        .ok_or_else(|| SettingsError::UnknownKnob {
            stage: stage.0.to_owned(),
            knob: knob.0.to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use lab_stages::StageRegistry;

    use super::*;

    const ECHO: StageId = StageId("teaching_echo");
    const WEIGHT: KnobId = KnobId("history_weight");

    fn defaults() -> SettingsSet {
        SettingsSet::defaults(&StageRegistry::builtin())
    }

    fn weight(settings: &SettingsSet) -> f64 {
        settings
            .stage(ECHO)
            .and_then(|stage| stage.knobs().value(WEIGHT))
            .map(|value| value.get())
            .expect("ручка есть")
    }

    #[test]
    fn knob_edit_changes_the_set_and_repeat_reports_no_change() {
        let mut settings = defaults();
        let edit = StageEdit::Knob {
            stage: ECHO,
            knob: WEIGHT,
            value: 0.8,
        };
        assert!(apply_edit(&mut settings, edit).expect("значение верно"));
        assert_eq!(weight(&settings), 0.8);
        assert!(!apply_edit(&mut settings, edit).expect("значение верно"));
    }

    #[test]
    fn activity_and_resets_work_and_leave_other_stages_alone() {
        let mut settings = defaults();
        assert!(
            apply_edit(
                &mut settings,
                StageEdit::Activity {
                    stage: ECHO,
                    activity: StageActivity::Enabled
                }
            )
            .expect("стадия есть")
        );
        assert_eq!(
            settings.stage(ECHO).map(|stage| stage.activity()),
            Some(StageActivity::Enabled)
        );
        apply_edit(
            &mut settings,
            StageEdit::Knob {
                stage: ECHO,
                knob: WEIGHT,
                value: 0.1,
            },
        )
        .expect("значение верно");
        assert!(
            apply_edit(
                &mut settings,
                StageEdit::ResetKnob {
                    stage: ECHO,
                    knob: WEIGHT
                }
            )
            .expect("ручка есть")
        );
        assert_eq!(weight(&settings), 0.5);
        // Сброс ручки не выключает стадию.
        assert_eq!(
            settings.stage(ECHO).map(|stage| stage.activity()),
            Some(StageActivity::Enabled)
        );
        // Сброс уже сброшенной стадии — не изменение.
        assert!(!apply_edit(&mut settings, StageEdit::ResetStage { stage: ECHO }).expect("стадия есть"));
    }

    #[test]
    fn bad_edits_report_the_offending_names_and_keep_the_set() {
        let mut settings = defaults();
        let snapshot = settings.clone();
        let out_of_range = apply_edit(
            &mut settings,
            StageEdit::Knob {
                stage: ECHO,
                knob: WEIGHT,
                value: 5.0,
            },
        )
        .expect_err("вне диапазона");
        assert!(out_of_range.to_string().contains("teaching_echo.history_weight"));
        let unknown =
            apply_edit(&mut settings, StageEdit::ResetStage { stage: StageId("nope") }).expect_err("нет стадии");
        assert!(unknown.to_string().contains("nope"));
        assert_eq!(settings, snapshot);
    }
}
