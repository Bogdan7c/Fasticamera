//! Модель страницы `Debug` и входа на неё (FR16–FR19): что показывается по снимку и что уходит по нажатию.

use settings_contract::{AppSettings, FlightRecorderSwitch, SettingChange};
use ui_kit::list::{RowAccessory, SwitchState};

use super::content_tests::{row, rows, simple};
use super::{RowIntent, SettingsPageConfig, SettingsPageConfigError, ToggleTarget};
use crate::settings_view::SettingsPage;

#[test]
fn debug_is_the_last_group_of_the_main_page_after_advanced() {
    let content = simple(SettingsPage::Main, &AppSettings::default());

    let last = content.groups.last().expect("группы есть");
    assert_eq!(last.rows.len(), 1);
    assert_eq!(last.rows[0].label, "Debug");
    assert_eq!(last.rows[0].intent, RowIntent::Open(SettingsPage::Debug));
    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    let advanced = labels
        .iter()
        .position(|label| *label == "Advanced")
        .expect("Advanced есть");
    assert_eq!(labels.iter().position(|label| *label == "Debug"), Some(advanced + 1));
}

#[test]
fn the_debug_page_has_the_switch_with_an_honest_footnote_and_the_clear_row() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());

    assert_eq!(content.title, "Debug");
    assert_eq!(content.back_label, "Settings");
    let switch = row(&content, "Flight Recorder");
    assert_eq!(
        switch.accessory,
        RowAccessory::Switch(SwitchState::Off),
        "по умолчанию журнал выключен"
    );
    assert_eq!(switch.intent, RowIntent::Toggle(ToggleTarget::FlightRecorder));
    let footnote = content
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.label == "Flight Recorder"))
        .and_then(|group| group.footnote.as_deref())
        .expect("под тумблером есть сноска");
    assert!(
        footnote.contains("Applies from the next recording"),
        "сноска честно говорит про следующую запись: {footnote}"
    );
    assert!(
        footnote.contains("app folder"),
        "сноска говорит, где лежат журналы: {footnote}"
    );
    assert_eq!(row(&content, "Clear Journals").intent, RowIntent::ClearJournals);
}

#[test]
fn the_switch_follows_the_snapshot_and_sends_the_matching_change() {
    let mut settings = AppSettings::default();
    settings.debug.flight_recorder = FlightRecorderSwitch::On;
    let content = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&content, "Flight Recorder").accessory,
        RowAccessory::Switch(SwitchState::On)
    );

    assert_eq!(
        ToggleTarget::FlightRecorder.change_for(SwitchState::On),
        SettingChange::FlightRecorder(FlightRecorderSwitch::On)
    );
    assert_eq!(
        ToggleTarget::FlightRecorder.change_for(SwitchState::Off),
        SettingChange::FlightRecorder(FlightRecorderSwitch::Off)
    );
}

#[test]
fn the_confirmation_window_comes_from_config_data_and_zero_is_refused() {
    assert_eq!(SettingsPageConfig::default().clear_journals_confirm_ms, 3_000);
    let from_data: SettingsPageConfig =
        serde_json::from_str(r#"{"clear_journals_confirm_ms":1500}"#).expect("конфиг с другим сроком");
    assert_eq!(from_data.clear_journals_confirm_ms, 1_500);
    assert_eq!(from_data.validate(), Ok(()));

    let zero = SettingsPageConfig {
        clear_journals_confirm_ms: 0,
        ..SettingsPageConfig::default()
    };
    assert_eq!(
        zero.validate(),
        Err(SettingsPageConfigError::ZeroClearJournalsConfirmWindow)
    );
}
