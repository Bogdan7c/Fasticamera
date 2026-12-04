//! Тесты набора настроек: круг «записал → прочитал», ошибки с именами, различия наборов.

use super::*;
use crate::stages::teaching_echo::{HISTORY_WEIGHT, STAGE as ECHO};

fn registry() -> StageRegistry {
    StageRegistry::builtin()
}

#[test]
fn defaults_have_every_stage_disabled_with_default_knobs() {
    let set = SettingsSet::defaults(&registry());
    assert_eq!(set.stages().len(), registry().factories().len());
    assert!(!set.has_enabled_stages());
    let echo = set.stage(ECHO.id).expect("учебная стадия в наборе");
    assert_eq!(echo.activity(), StageActivity::Disabled);
    assert_eq!(
        echo.knobs().value(HISTORY_WEIGHT.id).map(KnobValue::get),
        Some(HISTORY_WEIGHT.default)
    );
}

#[test]
fn saved_set_reads_back_equal() {
    let mut set = SettingsSet::defaults(&registry());
    set.set_activity(ECHO.id, StageActivity::Enabled).expect("стадия есть");
    set.set_knob(ECHO.id, HISTORY_WEIGHT.id, 0.25)
        .expect("значение в диапазоне");
    let text = set.to_json().expect("JSON");
    let read = SettingsSet::from_json(&text, &registry()).expect("набор читается");
    assert_eq!(read, set);
    assert!(text.contains("\"history_weight\": 0.25"), "{text}");
}

#[test]
fn unknown_knob_is_an_error_with_its_name() {
    let text = r#"{"format":"fasticamera-lab-settings","version":1,
        "stages":[{"stage":"teaching_echo","enabled":true,"knobs":{"history_weigth":0.3}}]}"#;
    let error = SettingsSet::from_json(text, &registry()).expect_err("опечатка в имени ручки");
    assert!(
        matches!(&error, SettingsError::UnknownKnob { stage, knob } if stage == "teaching_echo" && knob == "history_weigth"),
        "{error:?}"
    );
    assert!(error.to_string().contains("history_weigth"), "{error}");
}

#[test]
fn unknown_stage_duplicate_stage_and_bad_value_are_named() {
    let unknown = r#"{"format":"fasticamera-lab-settings","version":1,
        "stages":[{"stage":"magic","enabled":true,"knobs":{}}]}"#;
    assert!(matches!(
        SettingsSet::from_json(unknown, &registry()),
        Err(SettingsError::UnknownStage { stage }) if stage == "magic"
    ));
    let twice = r#"{"format":"fasticamera-lab-settings","version":1,"stages":[
        {"stage":"passthrough","enabled":true,"knobs":{}},
        {"stage":"passthrough","enabled":false,"knobs":{}}]}"#;
    assert!(matches!(
        SettingsSet::from_json(twice, &registry()),
        Err(SettingsError::DuplicateStage { stage }) if stage == "passthrough"
    ));
    let too_big = r#"{"format":"fasticamera-lab-settings","version":1,
        "stages":[{"stage":"teaching_echo","enabled":true,"knobs":{"history_weight":1.5}}]}"#;
    assert!(matches!(
        SettingsSet::from_json(too_big, &registry()),
        Err(SettingsError::BadKnobValue { knob, source: KnobValueError::OutOfRange { .. }, .. }) if knob == "history_weight"
    ));
}

#[test]
fn foreign_format_version_and_extra_keys_are_refused() {
    let foreign = r#"{"format":"something-else","version":1,"stages":[]}"#;
    assert!(matches!(
        SettingsSet::from_json(foreign, &registry()),
        Err(SettingsError::WrongFormat { found }) if found == "something-else"
    ));
    let future = r#"{"format":"fasticamera-lab-settings","version":2,"stages":[]}"#;
    assert!(matches!(
        SettingsSet::from_json(future, &registry()),
        Err(SettingsError::UnsupportedVersion { found: 2 })
    ));
    let extra_key = r#"{"format":"fasticamera-lab-settings","version":1,"stages":[],"comment":"x"}"#;
    let error = SettingsSet::from_json(extra_key, &registry()).expect_err("лишний ключ");
    assert!(error.to_string().contains("comment"), "{error}");
}

#[test]
fn missing_stage_and_missing_knob_take_defaults() {
    let partial = r#"{"format":"fasticamera-lab-settings","version":1,
        "stages":[{"stage":"teaching_echo","enabled":true,"knobs":{}}]}"#;
    let set = SettingsSet::from_json(partial, &registry()).expect("набор читается");
    let echo = set.stage(ECHO.id).expect("стадия");
    assert_eq!(echo.activity(), StageActivity::Enabled);
    assert_eq!(
        echo.knobs().value(HISTORY_WEIGHT.id).map(KnobValue::get),
        Some(HISTORY_WEIGHT.default)
    );
    let passthrough = set.stage(crate::stages::passthrough::STAGE.id).expect("стадия");
    assert_eq!(passthrough.activity(), StageActivity::Disabled);
}

#[test]
fn differences_name_activity_and_knob_changes_only() {
    let first = SettingsSet::defaults(&registry());
    let mut second = first.clone();
    assert!(first.differences(&second).is_empty());
    second.set_activity(ECHO.id, StageActivity::Enabled).expect("стадия");
    second.set_knob(ECHO.id, HISTORY_WEIGHT.id, 0.75).expect("значение");
    assert_eq!(
        first.differences(&second),
        vec![
            SettingDifference::Activity {
                stage: ECHO.id,
                first: StageActivity::Disabled,
                second: StageActivity::Enabled,
            },
            SettingDifference::Knob {
                stage: ECHO.id,
                knob: HISTORY_WEIGHT.id,
                first: HISTORY_WEIGHT.default_value(),
                second: HISTORY_WEIGHT.check(0.75).expect("значение"),
            },
        ]
    );
}

#[test]
fn reset_knobs_returns_defaults_and_keeps_activity() {
    let mut set = SettingsSet::defaults(&registry());
    set.set_activity(ECHO.id, StageActivity::Enabled).expect("стадия");
    set.set_knob(ECHO.id, HISTORY_WEIGHT.id, 0.1).expect("значение");
    set.reset_knobs(ECHO.id).expect("стадия");
    let echo = set.stage(ECHO.id).expect("стадия");
    assert_eq!(echo.activity(), StageActivity::Enabled);
    assert_eq!(
        echo.knobs().value(HISTORY_WEIGHT.id).map(KnobValue::get),
        Some(HISTORY_WEIGHT.default)
    );
    // Ручка, которой у стадии нет, — ошибка, а не молчание.
    assert!(matches!(
        set.set_knob(ECHO.id, KnobId("nope"), 0.1),
        Err(SettingsError::UnknownKnob { .. })
    ));
}

mod choices {
    //! Ручки-выборы в наборе: хранятся именем возможности, читаются обратно, ошибки называют имена.

    use super::*;
    use crate::stages::temporal::common_knobs::{
        ALIGNMENT, ALIGNMENT_GYRO, ALIGNMENT_TRIPOD, SAMPLER, SAMPLER_CATMULL_ROM, SAMPLER_NEAREST,
    };
    use crate::stages::temporal::noise_check::{STAGE as NOISE_CHECK, STRICTNESS};

    #[test]
    fn defaults_of_choice_knobs_are_their_default_options() {
        let set = SettingsSet::defaults(&registry());
        let stage = set.stage(NOISE_CHECK.id).expect("стадия в реестре");
        assert_eq!(stage.knobs().choice(SAMPLER.id), Some(SAMPLER_CATMULL_ROM));
        assert_eq!(stage.knobs().choice(ALIGNMENT.id), Some(ALIGNMENT.default));
        // Числовой вопрос к ручке-выбору — «нет числа», а не подмена.
        assert_eq!(stage.knobs().value(SAMPLER.id), None);
    }

    #[test]
    fn choice_is_saved_by_option_id_and_reads_back_equal() {
        let mut set = SettingsSet::defaults(&registry());
        set.set_activity(NOISE_CHECK.id, StageActivity::Enabled)
            .expect("стадия");
        set.set_choice(NOISE_CHECK.id, SAMPLER.id, "nearest")
            .expect("возможность есть");
        set.set_choice(NOISE_CHECK.id, ALIGNMENT.id, "tripod")
            .expect("возможность есть");
        set.set_knob(NOISE_CHECK.id, STRICTNESS.id, 3.0).expect("в диапазоне");
        let text = set.to_json().expect("JSON");
        assert!(text.contains("\"sampler\": \"nearest\""), "{text}");
        assert!(text.contains("\"alignment\": \"tripod\""), "{text}");
        assert!(text.contains("\"strictness\": 3.0"), "{text}");
        let read = SettingsSet::from_json(&text, &registry()).expect("набор читается");
        assert_eq!(read, set);
        let stage = read.stage(NOISE_CHECK.id).expect("стадия");
        assert_eq!(stage.knobs().choice(SAMPLER.id), Some(SAMPLER_NEAREST));
        assert_eq!(stage.knobs().choice(ALIGNMENT.id), Some(ALIGNMENT_TRIPOD));
    }

    #[test]
    fn unknown_option_is_an_error_naming_stage_knob_option_and_the_known_ones() {
        let text = r#"{"format":"fasticamera-lab-settings","version":1,
            "stages":[{"stage":"temporal_noise_check","enabled":true,"knobs":{"sampler":"lanczos"}}]}"#;
        let error = SettingsSet::from_json(text, &registry()).expect_err("нет такой выборки");
        assert!(
            matches!(&error, SettingsError::BadKnobValue { stage, knob, source: KnobValueError::UnknownOption { option, .. } }
                if stage == "temporal_noise_check" && knob == "sampler" && option == "lanczos"),
            "{error:?}"
        );
        let message = error.to_string();
        for name in ["temporal_noise_check", "sampler", "lanczos", "catmull_rom"] {
            assert!(message.contains(name), "{name}: {message}");
        }
        let mut set = SettingsSet::defaults(&registry());
        assert!(matches!(
            set.set_choice(NOISE_CHECK.id, SAMPLER.id, "lanczos"),
            Err(SettingsError::BadKnobValue {
                source: KnobValueError::UnknownOption { .. },
                ..
            })
        ));
        // Неудачная попытка не меняет набор.
        assert_eq!(set, SettingsSet::defaults(&registry()));
    }

    #[test]
    fn a_value_of_the_wrong_kind_is_named_both_ways() {
        let number_for_choice = r#"{"format":"fasticamera-lab-settings","version":1,
            "stages":[{"stage":"temporal_noise_check","enabled":true,"knobs":{"alignment":1}}]}"#;
        assert!(matches!(
            SettingsSet::from_json(number_for_choice, &registry()),
            Err(SettingsError::BadKnobValue { knob, source: KnobValueError::WrongKind { expected: crate::KnobKind::Choice, .. }, .. })
                if knob == "alignment"
        ));
        let text_for_number = r#"{"format":"fasticamera-lab-settings","version":1,
            "stages":[{"stage":"temporal_noise_check","enabled":true,"knobs":{"strictness":"strict"}}]}"#;
        assert!(matches!(
            SettingsSet::from_json(text_for_number, &registry()),
            Err(SettingsError::BadKnobValue { knob, source: KnobValueError::WrongKind { expected: crate::KnobKind::Number, .. }, .. })
                if knob == "strictness"
        ));
        let mut set = SettingsSet::defaults(&registry());
        assert!(set.set_knob(NOISE_CHECK.id, ALIGNMENT.id, 1.0).is_err());
        assert!(set.set_choice(NOISE_CHECK.id, STRICTNESS.id, "strict").is_err());
    }

    #[test]
    fn an_old_numbers_only_file_still_reads_and_choices_take_defaults() {
        // Файл версии 1 до ручек-выборов: только числа.
        let old = r#"{"format":"fasticamera-lab-settings","version":1,
            "stages":[{"stage":"teaching_echo","enabled":true,"knobs":{"history_weight":0.25}}]}"#;
        let set = SettingsSet::from_json(old, &registry()).expect("старый набор читается");
        assert_eq!(
            set.stage(ECHO.id)
                .and_then(|stage| stage.knobs().value(HISTORY_WEIGHT.id))
                .map(KnobValue::get),
            Some(0.25)
        );
        let temporal = set.stage(NOISE_CHECK.id).expect("новая стадия — с умолчаниями");
        assert_eq!(temporal.activity(), StageActivity::Disabled);
        assert_eq!(temporal.knobs().choice(ALIGNMENT.id), Some(ALIGNMENT.default));
    }

    #[test]
    fn alignment_tolerance_round_trips_and_a_set_saved_before_it_reads_with_the_default() {
        use crate::stages::temporal::common_knobs::ALIGNMENT_TOLERANCE;
        use crate::stages::temporal::common_knobs::common_knobs;

        let mut set = SettingsSet::defaults(&registry());
        set.set_knob(NOISE_CHECK.id, ALIGNMENT_TOLERANCE.id, 1.25)
            .expect("в диапазоне");
        let text = set.to_json().expect("JSON");
        assert!(text.contains("\"alignment_tolerance\": 1.25"), "{text}");
        let read = SettingsSet::from_json(&text, &registry()).expect("набор читается");
        assert_eq!(read, set);
        let knobs = read.stage(NOISE_CHECK.id).expect("стадия").knobs();
        assert_eq!(common_knobs(knobs).unwrap().params.alignment_tolerance.pixels(), 1.25);

        // Набор владельца, сохранённый до ручки допуска (дословно `k1_nearest.json`).
        let old = r#"{"format":"fasticamera-lab-settings","version":1,"stages":[{"stage":"temporal_noise_check","enabled":true,"knobs":{"strength":1.0,"strictness":2.0,"shadow_strictness":1.0,"shadow_level":0.02,"accumulation_limit":16.0,"sampler":"nearest","alignment":"gyro_and_image"}}]}"#;
        let old_set = SettingsSet::from_json(old, &registry()).expect("старый набор читается");
        let knobs = old_set.stage(NOISE_CHECK.id).expect("стадия").knobs();
        assert_eq!(
            knobs.value(ALIGNMENT_TOLERANCE.id).map(KnobValue::get),
            Some(ALIGNMENT_TOLERANCE.default)
        );
        assert_eq!(knobs.choice(SAMPLER.id), Some(SAMPLER_NEAREST));

        let out_of_range = r#"{"format":"fasticamera-lab-settings","version":1,
            "stages":[{"stage":"temporal_noise_check","enabled":true,"knobs":{"alignment_tolerance":5.0}}]}"#;
        assert!(matches!(
            SettingsSet::from_json(out_of_range, &registry()),
            Err(SettingsError::BadKnobValue { knob, source: KnobValueError::OutOfRange { .. }, .. })
                if knob == "alignment_tolerance"
        ));
    }

    #[test]
    fn an_out_of_range_temporal_knob_is_refused_with_stage_and_knob_names() {
        let text = r#"{"format":"fasticamera-lab-settings","version":1,
            "stages":[{"stage":"temporal_noise_check","enabled":true,"knobs":{"strictness":9.0}}]}"#;
        let error = SettingsSet::from_json(text, &registry()).expect_err("строгость выше 8σ");
        assert!(
            matches!(&error, SettingsError::BadKnobValue { stage, knob, source: KnobValueError::OutOfRange { min, max, .. } }
                if stage == "temporal_noise_check" && knob == "strictness" && *min == 0.5 && *max == 8.0),
            "{error:?}"
        );
        assert!(error.to_string().contains("temporal_noise_check.strictness"), "{error}");
    }

    #[test]
    fn differences_name_a_changed_choice() {
        let first = SettingsSet::defaults(&registry());
        let mut second = first.clone();
        second
            .set_choice(NOISE_CHECK.id, ALIGNMENT.id, "gyro")
            .expect("возможность есть");
        assert_eq!(
            first.differences(&second),
            vec![SettingDifference::Choice {
                stage: NOISE_CHECK.id,
                knob: ALIGNMENT.id,
                first: ALIGNMENT.default,
                second: ALIGNMENT_GYRO,
            }]
        );
    }

    #[test]
    fn repo_default_denoise_preset_opens_cleanly_in_lab_stages() {
        let json = include_str!("../../../device-profiles/denoise/06-bilateral-default.json");
        let set = SettingsSet::from_json(json, &StageRegistry::builtin())
            .expect("06-bilateral-default.json должен читаться стендом (DN15)");
        assert_eq!(
            set.stage(crate::stages::hot_pixels::STAGE.id).unwrap().activity(),
            StageActivity::Enabled
        );
        assert_eq!(
            set.stage(crate::stages::temporal::noise_check::STAGE.id)
                .unwrap()
                .activity(),
            StageActivity::Enabled
        );
        assert_eq!(
            set.stage(crate::stages::spatial::bilateral::STAGE.id)
                .unwrap()
                .activity(),
            StageActivity::Enabled
        );
    }
}
