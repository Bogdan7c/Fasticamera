//! Тесты сервиса вида: намерение → что изменилось → слать ли вид рендеру и просить ли запись файла.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use look_contract::{
    BuiltinPreset, GlobalKnob, LookIntent, LookKnob, LookRecipe, PresetError, PresetId, PresetName, UserPresetId,
};
use look_presets::{
    LibraryChange, LibrarySnapshot, LoadOutcome, OpenedPresets, PresetFileStore, PresetStoreConfig, SaveOutcome,
    SaveRequestOutcome,
};

use super::*;
use crate::look_test_support::{StubPersistence, contrast_look, default_environment, handle_with};

fn name(raw: &str) -> PresetName {
    PresetName::new(raw).expect("имя")
}

#[test]
fn a_new_look_goes_to_the_render_and_to_the_file_with_the_same_values() {
    let stub = StubPersistence::accepting();
    let handle = handle_with(stub.clone());

    let applied = handle
        .apply(LookIntent::SetLook(contrast_look(0.5)))
        .expect("применено");

    assert_eq!(applied.change, LibraryChange::VisibleLookAndStoredState);
    assert_eq!(applied.look_for_render.as_deref(), Some(&contrast_look(0.5)));
    assert_eq!(applied.save_request, Some(SaveRequestOutcome::Queued));
    // В файл уходит снимок библиотеки именно с этими правками поверх активного пресета.
    let requested = stub.requested();
    assert_eq!(requested.len(), 1);
    assert_eq!(
        requested[0].edits,
        Some(LookRecipe {
            base: handle.active_recipe().base,
            settings: contrast_look(0.5),
        })
    );
    assert_eq!(handle.active_settings(), contrast_look(0.5));
}

#[test]
fn renaming_changes_only_the_stored_state_so_the_render_gets_nothing() {
    let stub = StubPersistence::accepting();
    let handle = handle_with(stub.clone());
    handle.apply(LookIntent::SetLook(contrast_look(0.5))).expect("правки");
    handle
        .apply(LookIntent::SaveAsNewPreset(name("Mine")))
        .expect("сохранён как пресет");
    let user = match handle.active_look().preset {
        PresetId::User(id) => id,
        other => panic!("активным должен стать новый пресет, а не {other:?}"),
    };
    let requests_before = stub.requested().len();

    let applied = handle
        .apply(LookIntent::RenamePreset {
            preset: user,
            name: name("Renamed"),
        })
        .expect("переименован");

    assert_eq!(applied.change, LibraryChange::StoredStateOnly);
    assert!(applied.look_for_render.is_none(), "картинка не изменилась");
    assert_eq!(stub.requested().len(), requests_before + 1, "а файл переписать надо");
}

#[test]
fn a_repeat_that_changes_nothing_sends_nothing_and_asks_for_no_write() {
    let stub = StubPersistence::accepting();
    let handle = handle_with(stub.clone());

    let applied = handle
        .apply(LookIntent::SelectPreset(handle.active_look().preset))
        .expect("выбор текущего");

    assert_eq!(applied.change, LibraryChange::Unchanged);
    assert!(applied.look_for_render.is_none());
    assert_eq!(applied.save_request, None);
    assert!(stub.requested().is_empty());
}

#[test]
fn a_rejected_intent_returns_the_distinct_error_and_leaves_state_and_file_alone() {
    let stub = StubPersistence::accepting();
    let handle = handle_with(stub.clone());
    handle.apply(LookIntent::SetLook(contrast_look(0.5))).expect("правки");
    let before = handle.active_look();
    let requests_before = stub.requested().len();

    let builtin_name = PresetStoreConfig::default().builtin_names.honest;
    let taken = handle.apply(LookIntent::SaveAsNewPreset(name(&builtin_name)));
    let read_only = handle.apply(LookIntent::OverwritePreset(look_contract::UserPresetId(999)));

    assert_eq!(taken.unwrap_err(), PresetError::NameTaken);
    assert!(matches!(read_only.unwrap_err(), PresetError::NotFound(_)));
    assert_eq!(handle.active_look(), before, "отказ не меняет вид");
    assert_eq!(stub.requested().len(), requests_before, "и не просит запись");
}

#[test]
fn without_a_writer_the_request_is_reported_closed_and_the_look_still_applies() {
    let config = PresetStoreConfig::default();
    let handle = LookHandle::in_memory(&config, &default_environment()).expect("конфиг по умолчанию верен");

    let applied = handle
        .apply(LookIntent::SetLook(contrast_look(0.25)))
        .expect("применено");

    assert_eq!(applied.save_request, Some(SaveRequestOutcome::Closed));
    assert_eq!(handle.active_settings(), contrast_look(0.25), "вид живёт в памяти");
    assert_eq!(handle.startup(), LookStartup::InMemoryOnly);
}

#[test]
fn a_fresh_library_starts_on_the_configured_startup_preset() {
    let config = PresetStoreConfig::default();
    let handle = LookHandle::in_memory(&config, &default_environment()).expect("конфиг по умолчанию верен");

    assert_eq!(handle.active_look().preset, PresetId::Builtin(BuiltinPreset::AsEye));
}

#[test]
fn the_revision_moves_only_when_the_stored_state_changes() {
    let handle = handle_with(StubPersistence::accepting());
    let start = handle.revision();

    handle
        .apply(LookIntent::SetLook(contrast_look(0.5)))
        .expect("применено");
    let after_edit = handle.revision();
    assert_eq!(after_edit, start + 1, "правка двигает номер");

    handle
        .apply(LookIntent::SetLook(contrast_look(0.5)))
        .expect("применено");
    assert_eq!(handle.revision(), after_edit, "то же значение: ничего не изменилось");

    let rejected = handle.apply(LookIntent::RenamePreset {
        preset: look_contract::UserPresetId(99),
        name: name("Ghost"),
    });
    assert!(rejected.is_err());
    assert_eq!(handle.revision(), after_edit, "отказ номер не двигает");

    handle
        .apply(LookIntent::SaveAsNewPreset(name("Mine")))
        .expect("применено");
    assert_eq!(
        handle.revision(),
        after_edit + 1,
        "новый пресет (список изменился, вид тот же)"
    );
}

#[test]
fn only_the_bad_startup_outcomes_have_a_problem_for_the_screen() {
    assert_eq!(
        LookStartup::Quarantined.problem(),
        Some(look_contract::LookProblemKind::PresetsReset)
    );
    for refused in [LookStartup::QuarantineFailed, LookStartup::Unreadable] {
        assert_eq!(
            refused.problem(),
            Some(look_contract::LookProblemKind::SavesRefused),
            "{refused:?}"
        );
    }
    for normal in [
        LookStartup::InMemoryOnly,
        LookStartup::NoFileYet,
        LookStartup::Loaded,
        LookStartup::Migrated { from_version: 1 },
    ] {
        assert_eq!(normal.problem(), None, "{normal:?}");
    }
}

#[test]
fn the_startup_problem_is_held_until_a_screen_confirms_it_was_shown_through_the_shared_handle() {
    let library = look_presets::PresetLibrary::new(
        PresetStoreConfig::default()
            .builtin_catalog(&default_environment())
            .expect("каталог"),
    );
    let handle = LookHandle::new(LookService::new(
        library,
        Box::new(crate::look_service::NoLookPersistence),
        LookStartup::Quarantined,
    ));
    let other_clone = handle.clone();
    assert_eq!(
        handle.pending_startup_problem(),
        Some(look_contract::LookProblemKind::PresetsReset)
    );
    assert_eq!(
        other_clone.pending_startup_problem(),
        Some(look_contract::LookProblemKind::PresetsReset),
        "пока показ не подтверждён, проблема держится (экран мог быть пересоздан до входа в раздел)"
    );
    handle.acknowledge_startup_problem();
    assert_eq!(
        other_clone.pending_startup_problem(),
        None,
        "после подтверждения показа проблему не получает никто"
    );
}

#[test]
fn a_look_for_this_run_is_shown_and_never_asks_to_write_the_presets_file() {
    let stub = StubPersistence::accepting();
    let handle = handle_with(stub.clone());
    let revision = handle.revision();
    let recipe = LookRecipe {
        base: handle.active_recipe().base,
        settings: contrast_look(0.5),
    };

    handle.show_for_this_run(recipe.clone()).expect("вид принят");

    assert_eq!(handle.active_recipe(), recipe);
    assert!(handle.revision() > revision, "экран обязан заметить новый вид");
    assert_eq!(stub.requested().len(), 0, "файл пресетов владельца не переписывается");

    // Тот же вид второй раз ничего не меняет.
    let revision = handle.revision();
    handle.show_for_this_run(recipe.clone()).expect("вид принят");
    assert_eq!(handle.revision(), revision);
}

/// Пишет файл пресетов сразу и тем же писателем, что и приложение: тест читает байты без ожидания потока записи.
struct WritingPersistence(PresetFileStore);

impl LookPersistence for WritingPersistence {
    fn request_save(&self, snapshot: LibrarySnapshot) -> SaveRequestOutcome {
        self.0.save(&snapshot).expect("файл пресетов записан");
        SaveRequestOutcome::Queued
    }

    fn drain_outcomes(&self) -> Vec<SaveOutcome> {
        Vec::new()
    }
}

/// Своя пустая папка с файлом пресетов; удаляется в конце теста.
struct PresetsDir(PathBuf);

impl PresetsDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "fasticamera-look-service-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("папка теста");
        Self(path)
    }

    fn open(&self) -> OpenedPresets {
        open_presets(&self.0)
    }

    /// Служба поверх файла этой папки.
    fn handle(&self) -> LookHandle {
        let opened = self.open();
        let startup = LookStartup::of_outcome(&opened.outcome);
        LookHandle::new(LookService::new(
            opened.library,
            Box::new(WritingPersistence(opened.store)),
            startup,
        ))
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.0.join(PresetStoreConfig::default().file_name)).expect("файл пресетов")
    }
}

impl Drop for PresetsDir {
    fn drop(&mut self) {
        // Остаток во временной папке не мешает: имя уникально.
        let _cleanup = std::fs::remove_dir_all(&self.0);
    }
}

fn open_presets(directory: &Path) -> OpenedPresets {
    PresetFileStore::open(directory, &PresetStoreConfig::default(), &default_environment(), &[]).expect("хранилище")
}

fn scene_recipe(handle: &LookHandle) -> LookRecipe {
    LookRecipe {
        base: handle.active_recipe().base,
        settings: contrast_look(0.5),
    }
}

fn active_user_preset(handle: &LookHandle) -> UserPresetId {
    match handle.active_look().preset {
        PresetId::User(id) => id,
        other => panic!("активным должен быть свой пресет, а не {other:?}"),
    }
}

fn turn_saturation(handle: &LookHandle) {
    handle
        .apply(LookIntent::SetKnob {
            knob: GlobalKnob::Saturation,
            value: LookKnob::new(-0.5).expect("ручка"),
        })
        .expect("ручка повёрнута");
}

#[test]
fn an_ordinary_launch_writes_what_the_person_sees_byte_for_byte() {
    let app = PresetsDir::new();
    let handle = app.handle();

    handle.apply(LookIntent::SetLook(contrast_look(0.25))).expect("правка");

    let reference = PresetsDir::new();
    reference
        .open()
        .store
        .save(&LibrarySnapshot {
            next_id: 1,
            active: PresetId::Builtin(BuiltinPreset::AsEye),
            edits: Some(handle.active_recipe()),
            user_presets: Vec::new(),
        })
        .expect("эталон записан");
    assert_eq!(app.bytes(), reference.bytes());
}

#[test]
fn during_a_look_for_this_run_the_file_keeps_the_owner_view_whatever_is_turned() {
    let app = PresetsDir::new();
    let handle = app.handle();
    handle
        .apply(LookIntent::SetLook(contrast_look(0.25)))
        .expect("вид владельца");
    let owner_bytes = app.bytes();

    handle.show_for_this_run(scene_recipe(&handle)).expect("вид прогона");
    assert_eq!(app.bytes(), owner_bytes, "сам вид прогона файл не трогает");

    turn_saturation(&handle);
    assert_eq!(app.bytes(), owner_bytes, "правка ручки поверх вида прогона");
    assert_ne!(
        handle.active_settings(),
        contrast_look(0.5),
        "а на экране она действует"
    );

    handle
        .apply(LookIntent::SelectPreset(PresetId::Builtin(BuiltinPreset::Honest)))
        .expect("выбор пресета");
    assert_eq!(app.bytes(), owner_bytes, "выбор другого пресета в прогоне");
}

#[test]
fn presets_made_renamed_and_deleted_during_the_run_are_stored_as_usual() {
    let app = PresetsDir::new();
    let handle = app.handle();
    handle
        .apply(LookIntent::SetLook(contrast_look(0.25)))
        .expect("вид владельца");
    let owner_view = handle.active_look();
    handle.show_for_this_run(scene_recipe(&handle)).expect("вид прогона");

    handle
        .apply(LookIntent::SaveAsNewPreset(name("From run")))
        .expect("новый пресет");
    let made = active_user_preset(&handle);
    handle
        .apply(LookIntent::RenamePreset {
            preset: made,
            name: name("Kept"),
        })
        .expect("переименован");

    let next_start = app.handle();
    assert_eq!(next_start.active_look(), owner_view, "активный вид — прежний");
    let stored = next_start.view_state().presets;
    assert!(stored.iter().any(|preset| preset.name == name("Kept")), "{stored:?}");

    handle.apply(LookIntent::DeletePreset(made)).expect("удалён");
    let next_start = app.handle();
    assert_eq!(next_start.active_look(), owner_view);
    assert_eq!(next_start.view_state().presets.len(), 2, "остались только встроенные");
}

#[test]
fn overwriting_or_deleting_the_owner_preset_during_the_run_leaves_a_readable_file() {
    let app = PresetsDir::new();
    let handle = app.handle();
    handle.apply(LookIntent::SetLook(contrast_look(0.25))).expect("вид");
    handle.apply(LookIntent::SaveAsNewPreset(name("Home"))).expect("пресет");
    let home = active_user_preset(&handle);
    let owner_recipe = handle.active_recipe();
    handle.show_for_this_run(scene_recipe(&handle)).expect("вид прогона");

    handle
        .apply(LookIntent::OverwritePreset(home))
        .expect("перезаписан видом прогона");
    let next_start = app.handle();
    assert_eq!(next_start.active_look().preset, PresetId::User(home));
    assert_eq!(
        next_start.active_recipe(),
        owner_recipe,
        "на экране владельца — прежний вид"
    );

    handle.apply(LookIntent::DeletePreset(home)).expect("удалён");
    let opened = app.open();
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: None });
    let active = opened.library.active_look();
    assert_eq!(active.preset, PresetId::Builtin(BuiltinPreset::AsEye));
    assert_eq!(
        active.recipe, active.preset_recipe,
        "чистый стартовый пресет, без правок"
    );
}
