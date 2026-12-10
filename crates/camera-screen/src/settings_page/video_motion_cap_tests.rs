//! Переключатель потолка выдержки видео (`Settings → Video › Stabilization & Camera`): что показывает строка по
//! настройке и что уходит владельцу настроек при нажатии.

use settings_contract::{AppSettings, MotionShutterCapSetting, SettingChange, SettingItem};
use ui_kit::list::{RowAccessory, SwitchState};

use super::content_tests::{row, simple};
use super::{RowIntent, SettingsPageConfig, ToggleTarget, current_page};
use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::settings_view::SettingsPage;
use crate::test_support::Screen;

const ROW_LABEL: &str = "Crisp motion shutter";

#[test]
fn the_row_follows_the_setting_and_explains_itself_in_the_group_footnote() {
    let mut settings = AppSettings::default();
    let default_page = simple(SettingsPage::Video, &settings);
    let default_row = row(&default_page, ROW_LABEL);
    assert_eq!(default_row.accessory, RowAccessory::Switch(SwitchState::On));
    assert_eq!(
        default_row.intent,
        RowIntent::Toggle(ToggleTarget::VideoMotionShutterCap)
    );
    let stabilization_group = default_page
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|candidate| candidate.label == ROW_LABEL))
        .expect("строка лежит в группе стабилизации");
    assert_eq!(
        stabilization_group.footnote.as_deref(),
        Some("Shorter shutter in Action and Horizon for crisper motion; released in low light.")
    );

    settings.video.motion_shutter_cap = MotionShutterCapSetting::Off;
    let off_page = simple(SettingsPage::Video, &settings);
    assert_eq!(
        row(&off_page, ROW_LABEL).accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
}

#[test]
fn the_switch_maps_to_the_two_setting_values_and_applies_immediately() {
    assert_eq!(
        ToggleTarget::VideoMotionShutterCap.change_for(SwitchState::Off),
        SettingChange::VideoMotionShutterCap(MotionShutterCapSetting::Off)
    );
    assert_eq!(
        ToggleTarget::VideoMotionShutterCap.change_for(SwitchState::On),
        SettingChange::VideoMotionShutterCap(MotionShutterCapSetting::OnForActionAndHorizon)
    );
    assert_eq!(
        SettingChange::VideoMotionShutterCap(MotionShutterCapSetting::Off).item(),
        SettingItem::VideoMotionShutterCap
    );
}

#[test]
fn toggling_the_row_on_the_live_screen_sends_exactly_that_change_to_the_settings_owner() {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(crate::tools::ToolId::Settings));
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Video));
    let page = current_page(&screen.state, &SettingsPageConfig::default()).expect("страница открыта");
    let RowIntent::Toggle(target) = row(&page, ROW_LABEL).intent.clone() else {
        panic!("строка должна быть переключателем");
    };

    let effects = screen
        .step(ScreenAction::SettingChangeRequested(
            target.change_for(SwitchState::Off),
        ))
        .effects;
    let sent: Vec<&SettingChange> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Settings(change) => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(
        sent,
        [&SettingChange::VideoMotionShutterCap(MotionShutterCapSetting::Off)]
    );
}
