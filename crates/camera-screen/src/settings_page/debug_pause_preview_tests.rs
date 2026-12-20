//! Строка «Pause Preview» страницы `Debug` (FR106): где стоит, что показывает по снимку, что уходит по нажатию и
//! что сноска говорит про паузу.

use settings_contract::{AppSettings, PausePreviewSwitch, SettingChange};
use ui_kit::list::{RowAccessory, SwitchState};

use super::content_tests::{row, rows, simple};
use super::{RowIntent, ToggleTarget, current_page};
use crate::action::ScreenAction;
use crate::settings_page::SettingsPageConfig;
use crate::settings_view::{SceneSharingStatus, SettingsPage};
use crate::test_support::{Screen, at_ms};
use crate::tools::ToolId;

#[test]
fn the_row_sits_right_under_share_scenes_and_is_on_by_default() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());

    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    let sharing = labels
        .iter()
        .position(|label| *label == "Share Scenes")
        .expect("раздача");
    assert_eq!(labels.get(sharing + 1), Some(&"Pause Preview"), "сразу под раздачей");
    let switch = row(&content, "Pause Preview");
    assert_eq!(
        switch.accessory,
        RowAccessory::Switch(SwitchState::On),
        "умолчание — включено"
    );
    assert_eq!(switch.intent, RowIntent::Toggle(ToggleTarget::DebugPausePreview));
}

#[test]
fn with_the_address_shown_the_row_stays_below_the_sharing_group() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::Tick(at_ms(0)));
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
    screen.step(ScreenAction::SceneSharingTapped);
    screen.step(ScreenAction::SceneSharingStatusChanged(SceneSharingStatus::Ready {
        address: "192.168.50.10:47110".to_owned(),
    }));

    let content = current_page(&screen.state, &SettingsPageConfig::default()).expect("страница открыта");

    let labels: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    let sharing = labels
        .iter()
        .position(|label| *label == "Share Scenes")
        .expect("раздача");
    assert_eq!(
        &labels[sharing..sharing + 3],
        ["Share Scenes", "Address", "Pause Preview"],
        "адрес остаётся в группе раздачи, строка паузы идёт следом"
    );
}

#[test]
fn the_row_follows_the_snapshot_and_a_flip_sends_the_matching_change() {
    let mut settings = AppSettings::default();
    settings.debug.pause_preview = PausePreviewSwitch::Off;
    let content = simple(SettingsPage::Debug, &settings);
    assert_eq!(
        row(&content, "Pause Preview").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );

    assert_eq!(
        ToggleTarget::DebugPausePreview.change_for(SwitchState::On),
        SettingChange::DebugPausePreview(PausePreviewSwitch::On)
    );
    assert_eq!(
        ToggleTarget::DebugPausePreview.change_for(SwitchState::Off),
        SettingChange::DebugPausePreview(PausePreviewSwitch::Off)
    );
}

#[test]
fn the_footnote_says_the_camera_pauses_while_scenes_are_shared() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());
    let footnote = content
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.label == "Pause Preview"))
        .and_then(|group| group.footnote.as_deref())
        .expect("под тумблером есть сноска");
    assert!(footnote.contains("While scenes are shared"), "{footnote}");
    assert!(footnote.contains("camera is paused"), "{footnote}");
    assert!(footnote.contains("cool"), "зачем: {footnote}");
}
