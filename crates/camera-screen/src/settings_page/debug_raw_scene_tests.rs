//! Страница `Debug`: тумблер «RAW Scene» и строка «Clear Scenes» (`sim-04`, FR70): что показывается по снимку и что
//! уходит по нажатию.

use settings_contract::{AppSettings, FlightRecorderSwitch, RawSceneSwitch, SettingChange};
use ui_kit::list::{RowAccessory, SwitchState};

use super::content_tests::{row, rows, simple};
use super::debug::show_clear_confirmation;
use super::{RowIntent, SettingsPageConfig, ToggleTarget};
use crate::settings_view::{ClearConfirmation, ClearTarget, SettingsPage};
use shell_contract::clock::MonotonicNanos;

fn armed(target: ClearTarget) -> ClearConfirmation {
    ClearConfirmation::Armed {
        target,
        deadline: MonotonicNanos::from_nanos(1),
    }
}

#[test]
fn the_raw_scene_switch_comes_right_after_flight_recorder_and_is_off_by_default() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());

    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    let journal = labels
        .iter()
        .position(|label| *label == "Flight Recorder")
        .expect("журнал");
    assert_eq!(labels.get(journal + 1), Some(&"RAW Scene"), "сразу после журнала");
    let switch = row(&content, "RAW Scene");
    assert_eq!(switch.accessory, RowAccessory::Switch(SwitchState::Off));
    assert_eq!(switch.intent, RowIntent::Toggle(ToggleTarget::DebugRawScene));
}

#[test]
fn the_raw_scene_switch_follows_the_snapshot_and_a_flip_sends_the_matching_change() {
    let mut settings = AppSettings::default();
    settings.debug.raw_scene = RawSceneSwitch::On;
    let content = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&content, "RAW Scene").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    assert_eq!(
        row(&content, "Flight Recorder").accessory,
        RowAccessory::Switch(SwitchState::Off),
        "включённая сцена не переключает строку журнала: журнал включён по факту, решает приложение"
    );

    assert_eq!(
        ToggleTarget::DebugRawScene.change_for(SwitchState::On),
        SettingChange::DebugRawScene(RawSceneSwitch::On)
    );
    assert_eq!(
        ToggleTarget::DebugRawScene.change_for(SwitchState::Off),
        SettingChange::DebugRawScene(RawSceneSwitch::Off)
    );
}

#[test]
fn the_raw_scene_footnote_says_what_the_record_button_does_and_when_it_applies() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());
    let footnote = content
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.label == "RAW Scene"))
        .and_then(|group| group.footnote.as_deref())
        .expect("под тумблером есть сноска");
    assert!(footnote.contains("record button"), "{footnote}");
    assert!(footnote.contains("instead of a video"), "{footnote}");
    assert!(
        footnote.contains("when you close Settings"),
        "момент вступления в силу (E100): {footnote}"
    );
    let journal = FlightRecorderSwitch::default();
    assert!(!journal.is_on(), "сноска про журнал и про сцену — разные группы");
}

#[test]
fn clear_scenes_is_a_double_tap_row_below_clear_journals() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());
    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    let journals = labels
        .iter()
        .position(|label| *label == "Clear Journals")
        .expect("журналы");
    assert_eq!(labels.get(journals + 1), Some(&"Clear Scenes"));
    let clear = row(&content, "Clear Scenes");
    assert_eq!(clear.intent, RowIntent::ClearScenes);
    assert_eq!(clear.accessory, RowAccessory::None);
}

#[test]
fn only_the_armed_clear_row_asks_to_tap_again() {
    let config = SettingsPageConfig::default();
    for (target, armed_label, idle_label) in [
        (ClearTarget::Journals, "Clear Journals", "Clear Scenes"),
        (ClearTarget::Scenes, "Clear Scenes", "Clear Journals"),
    ] {
        let mut content = simple(SettingsPage::Debug, &AppSettings::default());

        show_clear_confirmation(&mut content, armed(target), &config.text);

        let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
        assert_eq!(
            labels.iter().filter(|label| **label == "Tap Again to Clear").count(),
            1,
            "{target:?}: ровно одна строка просит подтвердить"
        );
        assert!(labels.contains(&idle_label), "{target:?}: другая строка в покое");
        assert!(
            !labels.contains(&armed_label),
            "{target:?}: взведённая строка сменила подпись"
        );
        let taken = rows(&content)
            .into_iter()
            .find(|row| row.label == "Tap Again to Clear")
            .expect("взведённая строка");
        let expected_intent = match target {
            ClearTarget::Journals => RowIntent::ClearJournals,
            ClearTarget::Scenes => RowIntent::ClearScenes,
        };
        assert_eq!(taken.intent, expected_intent, "подпись сменилась у своей строки");
    }
}

#[test]
fn an_idle_confirmation_changes_no_label() {
    let config = SettingsPageConfig::default();
    let mut content = simple(SettingsPage::Debug, &AppSettings::default());
    let before = content.clone();
    show_clear_confirmation(&mut content, ClearConfirmation::Idle, &config.text);
    assert_eq!(content, before);
}
