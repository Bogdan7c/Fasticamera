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
