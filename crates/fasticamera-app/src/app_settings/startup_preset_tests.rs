//! Тесты выбора пресета при запуске: на настоящей библиотеке в памяти, итог читаем из активного вида и плашки.

use look_contract::{EditState, GlobalKnob, PresetName};
use settings_contract::UserPresetKey;

use super::*;
use crate::look_test_support::{default_environment, knob};

/// Библиотека, где активен СВОЙ пресет с несохранёнными правками поверх; возвращает ручку и ключ своего пресета.
fn library_with_edited_user_preset() -> (LookHandle, UserPresetKey, PresetStoreConfig) {
    let config = PresetStoreConfig::default();
    let look = LookHandle::in_memory(&config, &default_environment()).expect("конфиг по умолчанию верен");
    look.apply(LookIntent::SetKnob {
        knob: GlobalKnob::Contrast,
        value: knob(0.4),
    })
    .expect("правка принята");
    look.apply(LookIntent::SaveAsNewPreset(PresetName::new("Mine").expect("имя")))
        .expect("сохранён свой пресет");
    // Правки поверх своего пресета: их запуск обязан сбросить.
    look.apply(LookIntent::SetKnob {
        knob: GlobalKnob::Contrast,
        value: knob(-0.6),
    })
    .expect("правка принята");
    let active = look.active_look();
    let PresetId::User(id) = active.preset else {
        panic!("активен не свой пресет: {:?}", active.preset);
    };
    assert_eq!(
        active.edits,
        EditState::EditedOnTop,
        "исходная позиция теста: правки есть"
    );
    (look, UserPresetKey(id.0), config)
}

#[test]
fn last_used_leaves_the_active_preset_and_its_edits_alone() {
    let (look, _key, config) = library_with_edited_user_preset();
    let before = look.active_look();
    assert_eq!(
        apply_startup_preset(&look, StartupPreset::LastUsed, &config),
        StartupPresetOutcome::LeftAsLastUsed
    );
    assert_eq!(look.active_look(), before, "ни пресет, ни правки не тронуты");
}

#[test]
fn a_builtin_startup_preset_becomes_active_and_the_unsaved_edits_are_dropped() {
    let (look, _key, config) = library_with_edited_user_preset();
    let outcome = apply_startup_preset(&look, StartupPreset::Builtin(BuiltinLook::Honest), &config);
    assert_eq!(
        outcome,
        StartupPresetOutcome::Selected(PresetId::Builtin(BuiltinPreset::Honest))
    );
    let active = look.active_look();
    assert_eq!(active.preset, PresetId::Builtin(BuiltinPreset::Honest));
    assert_eq!(
        active.edits,
        EditState::Clean,
        "правки поверх прошлого пресета сброшены"
    );
    assert_eq!(look.pending_startup_problem(), None, "проблемы нет");
}

#[test]
fn a_user_startup_preset_is_selected_and_its_own_edits_are_dropped() {
    let (look, key, config) = library_with_edited_user_preset();
    // Сначала уходим на встроенный, затем запуск возвращает свой пресет: правки к нему не вернутся.
    look.apply(LookIntent::SelectPreset(PresetId::Builtin(BuiltinPreset::Honest)))
        .expect("выбран встроенный");
    let outcome = apply_startup_preset(&look, StartupPreset::User(key), &config);
    assert_eq!(
        outcome,
        StartupPresetOutcome::Selected(PresetId::User(UserPresetId(key.0)))
    );
    assert_eq!(look.active_look().preset, PresetId::User(UserPresetId(key.0)));
    assert_eq!(look.active_look().edits, EditState::Clean);
}

#[test]
fn a_missing_user_preset_falls_back_to_the_builtin_default_and_raises_the_banner_problem() {
    let (look, key, config) = library_with_edited_user_preset();
    let missing = UserPresetKey(key.0 + 1000);
    let outcome = apply_startup_preset(&look, StartupPreset::User(missing), &config);
    let missing_id = PresetId::User(UserPresetId(missing.0));
    assert_eq!(
        outcome,
        StartupPresetOutcome::FellBackToBuiltinDefault { missing: missing_id }
    );
    let active = look.active_look();
    assert_eq!(
        active.preset,
        PresetId::Builtin(config.startup_preset),
        "встроенный по умолчанию"
    );
    assert_eq!(active.edits, EditState::Clean);
    assert_eq!(
        look.pending_startup_problem(),
        Some(LookProblemKind::Rejected(PresetError::NotFound(missing_id))),
        "плашка «PRESET MISSING» ждёт экран"
    );
}

#[test]
fn a_file_problem_already_waiting_is_not_overwritten_by_the_missing_preset() {
    let (look, key, config) = library_with_edited_user_preset();
    assert!(look.raise_startup_problem(LookProblemKind::PresetsReset));
    apply_startup_preset(&look, StartupPreset::User(UserPresetKey(key.0 + 1000)), &config);
    assert_eq!(
        look.pending_startup_problem(),
        Some(LookProblemKind::PresetsReset),
        "проблема файла важнее и осталась"
    );
    assert_eq!(look.active_look().preset, PresetId::Builtin(config.startup_preset));
}
