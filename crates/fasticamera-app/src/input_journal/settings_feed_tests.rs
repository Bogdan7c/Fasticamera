//! Тесты ленты входов настроек на настоящем журнале: что лежит в файле после открытия, изменения и смены файла.

use std::sync::Arc;

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, StoreConfig};
use frame_journal::input_reader::JournalInput;
use frame_journal::record::{InputCause, InputKind};
use settings_contract::{EvStep, MeteringPeriod, SettingChange, SettingsSnapshot};

use super::settings_feed::SettingsInputFeed;
use super::test_support::{LiveJournal, kinds_of};
use crate::flight_recorder::test_support::TempDirectory;

fn period(value: u8) -> MeteringPeriod {
    MeteringPeriod::try_from(value).expect("допустимая частота замера")
}

fn store_with(directory: &TempDirectory, pins: LaunchPins) -> SettingsStore {
    let config = StoreConfig {
        min_write_interval_ms: 0,
        launch_pins: pins,
        ..StoreConfig::default()
    };
    SettingsStore::open(directory.path(), &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store
}

fn applied(store: &SettingsStore, change: SettingChange) -> Arc<SettingsSnapshot> {
    match store.apply(change) {
        app_config::ChangeOutcome::Applied(snapshot) => snapshot,
        other => panic!("изменение не принято: {other:?}"),
    }
}

/// Состояние `settings_state` из файла: JSON настроек, имена закрепов и причина.
fn first_state(lines: &[frame_journal::input_reader::InputLine]) -> (serde_json::Value, Vec<String>, InputCause) {
    lines
        .iter()
        .find_map(|line| match &line.input {
            JournalInput::SettingsState(state) => Some((state.settings.clone(), state.pinned.clone(), state.cause)),
            _ => None,
        })
        .expect("в файле есть settings_state")
}

#[test]
fn the_state_in_force_is_written_at_the_start_of_the_file_with_the_launch_pins_applied() {
    let journal = LiveJournal::start("settings-state-pins");
    let directory = TempDirectory::new("settings-state-pins-store");
    // Человек выбрал частоту замера 2, запуск закрепил 7: действует 7, а в файле настроек остаётся 2.
    let store = store_with(
        &directory,
        LaunchPins {
            metering_period: Some(period(7)),
            ..LaunchPins::default()
        },
    );
    applied(&store, SettingChange::MeteringPeriod(period(2)));
    let mut feed = SettingsInputFeed::new(journal.sink());
    let file = journal.open_file("state.mp4");

    feed.observe(&store.snapshot(), &store.launch_pins());
    let lines = file.close_and_read();

    let (settings, pinned, cause) = first_state(&lines);
    assert_eq!(cause, InputCause::JournalFileStart);
    assert_eq!(pinned, ["metering_period"], "закреп назван");
    assert_eq!(
        settings["advanced"]["metering_period"],
        serde_json::to_value(period(7)).expect("значение сериализуется"),
        "в журнал уходит действующее значение с закрепом, а не выбор человека"
    );
}

#[test]
fn a_change_after_the_state_is_written_as_the_leaves_that_differ_and_has_no_frame_key() {
    let journal = LiveJournal::start("settings-change");
    let directory = TempDirectory::new("settings-change-store");
    let store = store_with(&directory, LaunchPins::default());
    let mut feed = SettingsInputFeed::new(journal.sink());
    let file = journal.open_file("change.mp4");
    feed.observe(&store.snapshot(), &store.launch_pins());

    let after = applied(&store, SettingChange::EvStep(EvStep::Whole));
    feed.observe(&after, &store.launch_pins());
    let lines = file.close_and_read();

    let state_index = kinds_of(&lines)
        .iter()
        .position(|kind| *kind == InputKind::SettingsState)
        .expect("состояние записано");
    let change_index = kinds_of(&lines)
        .iter()
        .position(|kind| *kind == InputKind::SettingsChange)
        .expect("изменение записано");
    assert!(
        lines[state_index].n < lines[change_index].n,
        "состояние стоит раньше изменения по номеру n"
    );
    let JournalInput::SettingsChange(change) = &lines[change_index].input else {
        panic!("ожидалось settings_change");
    };
    assert_eq!(change.changes.len(), 1, "изменился один лист: {:?}", change.changes);
    assert!(
        change.changes[0].path.ends_with("ev_step"),
        "путь листа: {}",
        change.changes[0].path
    );
    assert_eq!(change.changes[0].value, serde_json::json!("whole"));
}

#[test]
fn a_change_of_a_pinned_setting_leaves_the_effective_state_alone_and_writes_nothing() {
    let journal = LiveJournal::start("settings-pin-only");
    let directory = TempDirectory::new("settings-pin-only-store");
    let store = store_with(
        &directory,
        LaunchPins {
            metering_period: Some(period(7)),
            ..LaunchPins::default()
        },
    );
    let mut feed = SettingsInputFeed::new(journal.sink());
    let file = journal.open_file("pin-only.mp4");
    feed.observe(&store.snapshot(), &store.launch_pins());

    // Человек поменял выбор, но закреп сильнее: действующее значение осталось 7.
    let after = applied(&store, SettingChange::MeteringPeriod(period(3)));
    feed.observe(&after, &store.launch_pins());
    let lines = file.close_and_read();

    assert!(
        !kinds_of(&lines).contains(&InputKind::SettingsChange),
        "действующие настройки не изменились: записи об изменении быть не должно ({:?})",
        kinds_of(&lines)
    );
}

#[test]
fn every_new_journal_file_starts_with_the_state_in_force_even_when_nothing_changed() {
    let journal = LiveJournal::start("settings-per-file");
    let directory = TempDirectory::new("settings-per-file-store");
    let store = store_with(&directory, LaunchPins::default());
    let mut feed = SettingsInputFeed::new(journal.sink());

    let first = journal.open_file("first.mp4");
    feed.observe(&store.snapshot(), &store.launch_pins());
    let first_lines = first.close_and_read();
    let second = journal.open_file("second.mp4");
    feed.observe(&store.snapshot(), &store.launch_pins());
    let second_lines = second.close_and_read();

    for (name, lines) in [("первый", &first_lines), ("второй", &second_lines)] {
        let states = kinds_of(lines)
            .iter()
            .filter(|kind| **kind == InputKind::SettingsState)
            .count();
        assert!(
            states >= 1,
            "в {name} файле нет состояния настроек: {:?}",
            kinds_of(lines)
        );
    }
    assert!(
        !kinds_of(&second_lines).contains(&InputKind::SettingsChange),
        "ничего не менялось: во втором файле только повтор состояния"
    );
}

#[test]
fn a_disabled_journal_receives_nothing_and_the_feed_does_not_break() {
    let directory = TempDirectory::new("settings-disabled-store");
    let store = store_with(&directory, LaunchPins::default());
    let mut feed = SettingsInputFeed::new(frame_journal::JournalSink::disabled());

    feed.observe(&store.snapshot(), &store.launch_pins());
    let after = applied(&store, SettingChange::EvStep(EvStep::Half));
    feed.observe(&after, &store.launch_pins());

    assert!(
        !feed.is_recording_inputs(),
        "журнал выключен: лента сама это знает и работы не делает"
    );
}
