//! Группа «Scene Sharing» страницы `Debug` (`sim-04b`): что видно в каждом состоянии, чем строка не является
//! (не настройка), и что все символы текстов есть в запечённом атласе.

use std::collections::BTreeSet;

use settings_contract::AppSettings;
use ui_kit::list::{RowAccessory, SwitchState};

use super::content_tests::{row, rows, simple};
use super::debug_scene_sharing::{scene_sharing_group, show_scene_sharing};
use super::{DebugSettingsText, PageContent, RowIntent, SettingsPageConfig, current_page};
use crate::action::ScreenAction;
use crate::settings_view::{SceneSharing, SceneSharingStatus, SettingsPage};
use crate::test_support::{Screen, at_ms};
use crate::tools::ToolId;

const ADDRESS: &str = "192.168.50.10:47110";

fn group_of(content: &PageContent) -> &super::GroupContent {
    content
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.intent == RowIntent::SceneSharing))
        .expect("группа раздачи есть на странице")
}

fn labels(content: &PageContent) -> Vec<&str> {
    group_of(content).rows.iter().map(|row| row.label.as_str()).collect()
}

fn sharing_in(status: SceneSharingStatus, switched_on: bool) -> SceneSharing {
    let mut sharing = SceneSharing::default();
    if switched_on {
        sharing.tap();
        sharing.accept_status(status);
    }
    sharing
}

/// Страница `Debug`, собранная настоящим путём: действия экрана → `current_page`.
fn live_debug_page(actions: Vec<ScreenAction>) -> PageContent {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::Tick(at_ms(0)));
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
    for action in actions {
        screen.step(action);
    }
    current_page(&screen.state, &SettingsPageConfig::default()).expect("страница открыта")
}

#[test]
fn the_group_sits_right_after_the_raw_scene_group_and_is_off_by_default() {
    let content = simple(SettingsPage::Debug, &AppSettings::default());

    let all: Vec<_> = rows(&content).iter().map(|row| row.label.as_str()).collect();
    let raw = all.iter().position(|label| *label == "RAW Scene").expect("RAW Scene");
    // В группе сцены под самим тумблером — кадры-эталоны (FR124), группа раздачи идёт следом.
    assert_eq!(
        all.get(raw + 1..raw + 3),
        Some(&["Reference Frames", "Share Scenes"][..])
    );
    let switch = row(&content, "Share Scenes");
    assert_eq!(switch.accessory, RowAccessory::Switch(SwitchState::Off));
    assert_eq!(switch.intent, RowIntent::SceneSharing);
    assert_eq!(group_of(&content).caption.as_deref(), Some("Scene Sharing"));
    assert_eq!(labels(&content), ["Share Scenes"], "адреса при выключенном нет");
}

#[test]
fn every_status_has_its_own_footnote_and_only_ready_has_the_address_row() {
    let text = DebugSettingsText::default();
    let ready = SceneSharingStatus::Ready {
        address: ADDRESS.to_owned(),
    };
    let cases = [
        (
            sharing_in(SceneSharingStatus::Off, false),
            &text.scene_sharing_off_footnote,
            false,
        ),
        (
            sharing_in(SceneSharingStatus::Starting, true),
            &text.scene_sharing_starting_footnote,
            false,
        ),
        (sharing_in(ready, true), &text.scene_sharing_ready_footnote, true),
        (
            sharing_in(SceneSharingStatus::NoNetwork, true),
            &text.scene_sharing_no_network_footnote,
            false,
        ),
        (
            sharing_in(SceneSharingStatus::Failed, true),
            &text.scene_sharing_failed_footnote,
            false,
        ),
    ];
    let mut seen_footnotes = BTreeSet::new();
    for (sharing, expected_footnote, has_address) in cases {
        let group = scene_sharing_group(&sharing, &text);

        assert_eq!(
            group.footnote.as_deref(),
            Some(expected_footnote.as_str()),
            "{:?}",
            sharing.view()
        );
        let address_row = group.rows.iter().find(|row| row.label == "Address");
        assert_eq!(address_row.is_some(), has_address, "{:?}", sharing.view());
        if let Some(address_row) = address_row {
            assert_eq!(address_row.value.as_deref(), Some(ADDRESS));
            assert_eq!(address_row.intent, RowIntent::Inert, "адрес не нажимается");
            assert_eq!(address_row.accessory, RowAccessory::None);
        }
        assert!(
            seen_footnotes.insert(expected_footnote.clone()),
            "сноски состояний различаются"
        );
        let switch_on = !matches!(sharing.view(), crate::settings_view::SceneSharingView::Off);
        assert_eq!(
            group.rows[0].accessory,
            RowAccessory::Switch(if switch_on { SwitchState::On } else { SwitchState::Off })
        );
    }
}

#[test]
fn the_ready_footnote_tells_what_to_run_on_the_computer_and_warns_about_the_network() {
    let text = DebugSettingsText::default();
    assert!(text.scene_sharing_ready_footnote.contains("On your computer"));
    assert!(text.scene_sharing_ready_footnote.contains("Anyone on this Wi-Fi"));
    assert!(
        text.scene_sharing_off_footnote.contains("close the app"),
        "про выключение с закрытием приложения"
    );
}

#[test]
fn overlaying_the_live_state_replaces_only_the_sharing_group() {
    let config = SettingsPageConfig::default();
    let mut content = simple(SettingsPage::Debug, &AppSettings::default());
    let untouched = content.clone();
    let ready = sharing_in(
        SceneSharingStatus::Ready {
            address: ADDRESS.to_owned(),
        },
        true,
    );

    show_scene_sharing(&mut content, &ready, &config.text);

    assert_eq!(labels(&content), ["Share Scenes", "Address"]);
    for (index, group) in content.groups.iter().enumerate() {
        if group.rows.iter().all(|row| row.intent != RowIntent::SceneSharing) {
            assert_eq!(group, &untouched.groups[index], "группа {index} не тронута");
        }
    }
    assert_eq!(content.groups.len(), untouched.groups.len());
}

#[test]
fn a_page_without_the_sharing_group_is_left_as_it_was() {
    let config = SettingsPageConfig::default();
    let mut content = simple(SettingsPage::Main, &AppSettings::default());
    let before = content.clone();

    show_scene_sharing(
        &mut content,
        &sharing_in(SceneSharingStatus::Failed, true),
        &config.text,
    );

    assert_eq!(content, before);
}

#[test]
fn the_live_page_follows_the_screen_state_through_taps_and_facts() {
    let off = live_debug_page(vec![]);
    assert_eq!(
        row(&off, "Share Scenes").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );

    let starting = live_debug_page(vec![ScreenAction::SceneSharingTapped]);
    assert_eq!(
        row(&starting, "Share Scenes").accessory,
        RowAccessory::Switch(SwitchState::On)
    );
    assert_eq!(labels(&starting), ["Share Scenes"]);

    let ready = live_debug_page(vec![
        ScreenAction::SceneSharingTapped,
        ScreenAction::SceneSharingStatusChanged(SceneSharingStatus::Ready {
            address: ADDRESS.to_owned(),
        }),
    ]);
    assert_eq!(labels(&ready), ["Share Scenes", "Address"]);
    assert_eq!(row(&ready, "Address").value.as_deref(), Some(ADDRESS));

    let late = live_debug_page(vec![
        ScreenAction::SceneSharingTapped,
        ScreenAction::SceneSharingTapped,
        ScreenAction::SceneSharingStatusChanged(SceneSharingStatus::Ready {
            address: ADDRESS.to_owned(),
        }),
    ]);
    assert_eq!(
        row(&late, "Share Scenes").accessory,
        RowAccessory::Switch(SwitchState::Off)
    );
    assert_eq!(labels(&late), ["Share Scenes"], "поздний факт адреса не показывает");
}

#[test]
fn the_sharing_texts_and_a_sample_address_only_use_baked_atlas_glyphs() {
    let bake: serde_json::Value =
        serde_json::from_str(include_str!("../../../ui-draw/assets/bake.json")).expect("валидный bake.json");
    let charset = &bake["charset"];
    let mut allowed: BTreeSet<char> = charset["extra"].as_str().expect("extra").chars().collect();
    for range in charset["ranges"].as_array().expect("ranges") {
        let (from, to) = (range["from"].as_u64().expect("from"), range["to"].as_u64().expect("to"));
        allowed.extend((from..=to).filter_map(|code| u32::try_from(code).ok().and_then(char::from_u32)));
    }
    let text = DebugSettingsText::default();
    let samples = [
        &text.scene_sharing_group,
        &text.scene_sharing,
        &text.scene_sharing_address,
        &text.scene_sharing_off_footnote,
        &text.scene_sharing_starting_footnote,
        &text.scene_sharing_ready_footnote,
        &text.scene_sharing_no_network_footnote,
        &text.scene_sharing_failed_footnote,
        &ADDRESS.to_owned(),
    ];
    for sample in samples {
        assert!(!sample.is_empty());
        for symbol in sample.chars() {
            assert!(
                allowed.contains(&symbol),
                "символа {symbol:?} из «{sample}» нет в атласе"
            );
        }
    }
}
