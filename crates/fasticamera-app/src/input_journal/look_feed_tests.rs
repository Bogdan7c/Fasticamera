//! Тесты ленты `look_recipe` на настоящем журнале: что лежит в файле.

use frame_journal::input_reader::JournalInput;
use frame_journal::record::{InputCause, InputKind};
use look_contract::{LookRecipe, ToneBaseModel};

use super::look_feed::LookInputFeed;
use super::test_support::{LiveJournal, kinds_of};
use crate::look_effects::unlibraried_recipe;

fn recipe_on(base: ToneBaseModel) -> LookRecipe {
    LookRecipe {
        base,
        ..unlibraried_recipe()
    }
}

/// Рецепты из файла: (причина, отпечаток, основа тона из JSON).
fn recipes_in(lines: &[frame_journal::input_reader::InputLine]) -> Vec<(InputCause, Option<u64>, serde_json::Value)> {
    lines
        .iter()
        .filter_map(|line| match &line.input {
            JournalInput::LookRecipe(recipe) => Some((recipe.cause, recipe.fingerprint, recipe.recipe["base"].clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn the_recipe_in_force_is_repeated_once_per_file_and_carries_the_fingerprint() {
    let journal = LiveJournal::start("look-repeat");
    let mut feed = LookInputFeed::new(journal.sink());
    let recipe = recipe_on(ToneBaseModel::Agx);
    let file = journal.open_file("look-repeat.mp4");

    // На каждом кадре зовётся повтор: запись одна на файл, а не одна на кадр.
    for _ in 0..5 {
        feed.repeat_if_owed(|| recipe.clone());
    }
    let lines = file.close_and_read();

    let found: Vec<_> = recipes_in(&lines)
        .into_iter()
        .filter(|(cause, _, _)| *cause == InputCause::JournalFileStart)
        .collect();
    assert_eq!(
        found.len(),
        1,
        "повтор один на файл, а не на кадр: {:?}",
        kinds_of(&lines)
    );
    assert_eq!(found[0].1, Some(recipe.fingerprint()));
}

#[test]
fn a_changed_recipe_is_written_as_a_command_and_an_unchanged_one_is_not_repeated() {
    let journal = LiveJournal::start("look-change");
    let mut feed = LookInputFeed::new(journal.sink());
    let file = journal.open_file("look-change.mp4");
    feed.repeat_if_owed(|| recipe_on(ToneBaseModel::Agx));

    feed.note_changed(|| recipe_on(ToneBaseModel::Aces));
    feed.note_changed(|| recipe_on(ToneBaseModel::Aces));
    let lines = file.close_and_read();

    let commands: Vec<_> = recipes_in(&lines)
        .into_iter()
        .filter(|(cause, _, _)| *cause == InputCause::Command)
        .collect();
    assert_eq!(commands.len(), 1, "тот же отпечаток подряд не пишется: {commands:?}");
    assert_eq!(commands[0].1, Some(recipe_on(ToneBaseModel::Aces).fingerprint()));
    assert_eq!(
        commands[0].2,
        serde_json::to_value(ToneBaseModel::Aces).expect("основа сериализуется")
    );
}

#[test]
fn a_feed_without_a_journal_never_builds_the_recipe() {
    let mut feed = LookInputFeed::default();
    let mut built = 0;

    feed.repeat_if_owed(|| {
        built += 1;
        unlibraried_recipe()
    });
    feed.note_changed(|| {
        built += 1;
        unlibraried_recipe()
    });

    assert_eq!(
        built, 0,
        "журнал выключен: рецепт не собирается (E10: журнал только наблюдает)"
    );
}

#[test]
fn the_look_kind_is_a_human_input_kind_in_the_file() {
    let journal = LiveJournal::start("look-kind");
    let mut feed = LookInputFeed::new(journal.sink());
    let file = journal.open_file("look-kind.mp4");

    feed.note_changed(|| recipe_on(ToneBaseModel::Filmic));
    let lines = file.close_and_read();

    assert!(
        kinds_of(&lines).contains(&InputKind::LookRecipe),
        "{:?}",
        kinds_of(&lines)
    );
}

#[test]
fn the_next_file_gets_its_own_repeat_of_the_recipe_in_force() {
    let journal = LiveJournal::start("look-two-files");
    let mut feed = LookInputFeed::new(journal.sink());
    let recipe = recipe_on(ToneBaseModel::Legacy);

    let first = journal.open_file("look-one.mp4");
    feed.repeat_if_owed(|| recipe.clone());
    let first_lines = first.close_and_read();
    let second = journal.open_file("look-two.mp4");
    feed.repeat_if_owed(|| recipe.clone());
    let second_lines = second.close_and_read();

    for lines in [&first_lines, &second_lines] {
        let repeats = recipes_in(lines)
            .into_iter()
            .filter(|(cause, fingerprint, _)| {
                *cause == InputCause::JournalFileStart && *fingerprint == Some(recipe.fingerprint())
            })
            .count();
        assert_eq!(repeats, 1, "в каждом файле ровно один повтор: {:?}", kinds_of(lines));
    }
}

#[test]
fn a_change_right_after_a_new_file_opened_keeps_the_old_look_as_the_file_start_state() {
    use look_contract::LookIntent;

    use crate::gpu_test_support::RecordingRenderControl;
    use crate::look_effects::LookEffects;
    use crate::look_test_support::{StubPersistence, contrast_look, handle_with};

    // Настоящий исполнитель вида с настоящим журналом: ошибка была в порядке вызовов исполнителя, а не в ленте.
    let journal = LiveJournal::start("look-change-at-file-start");
    let mut effects = LookEffects::new(Some(handle_with(StubPersistence::accepting())));
    effects.attach_input_journal(journal.sink());
    let render = RecordingRenderControl::new();
    let file = journal.open_file("look-change-at-file-start.mp4");

    // Файл открылся, кадра (а с ним покадрового повтора) ещё не было — и сразу пришла правка.
    effects.run_intent(LookIntent::SetLook(contrast_look(0.5)), render.as_ref());
    let recipes = recipes_in(&file.close_and_read());

    // Строки по возрастанию `n`: сначала вид ДО правки как состояние начала файла, потом сама правка командой.
    let causes: Vec<InputCause> = recipes.iter().map(|(cause, _, _)| *cause).collect();
    assert_eq!(
        causes,
        [InputCause::JournalFileStart, InputCause::Command],
        "{recipes:?}"
    );
    let (start_state, change) = (&recipes[0], &recipes[1]);
    assert_ne!(
        start_state.1, change.1,
        "состояние начала файла — прежний вид, а не уже изменённый"
    );
}
