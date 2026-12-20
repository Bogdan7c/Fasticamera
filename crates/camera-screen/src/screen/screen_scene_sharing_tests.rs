//! Тумблер «Share Scenes» на живом экране (`sim-04b`): настоящее касание строки на странице `Debug` → действие →
//! эффект, ручка тумблера и строка адреса в списке рисования.

use ui_core::geometry::Point;
use ui_kit::tokens::TextRoleKind;

use super::{now, open_settings_page, route_current, scroll_to_bottom, settings_effects, tap_row};
use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::screen::test_rig::*;
use crate::settings_view::{SceneSharingStatus, SceneSharingSwitch, SettingsPage};
use crate::test_support::settings_facts;

const ADDRESS: &str = "192.168.50.10:47110";

fn ready() -> ScreenAction {
    ScreenAction::SceneSharingStatusChanged(SceneSharingStatus::Ready {
        address: ADDRESS.to_owned(),
    })
}

/// Живой экран на открытой странице `Debug`: путь человека — шторка, «Settings», прокрутка, строка «Debug».
fn rig_on_debug_page() -> Rig {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    scroll_to_bottom(&mut rig);
    tap_row(&mut rig, "Debug");
    rig.run(700);
    assert_eq!(route_current(&rig), Some(SettingsPage::Debug));
    rig.effects();
    rig
}

fn sharing_requests(effects: &[Effect]) -> Vec<SceneSharingSwitch> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::SetSceneSharing(requested) => Some(*requested),
            _ => None,
        })
        .collect()
}

fn knob(rig: &Rig) -> Option<f32> {
    rig.screen.settings_knob_progress("Share Scenes", now(rig))
}

fn footnote_under_the_switch(rig: &Rig) -> String {
    rig.screen
        .settings_page_content()
        .expect("страница открыта")
        .groups
        .iter()
        .find(|group| group.rows.iter().any(|row| row.label == "Share Scenes"))
        .and_then(|group| group.footnote.clone())
        .expect("под тумблером есть сноска")
}

fn address_is_drawn(rig: &Rig) -> bool {
    text_count_of(&rig.last, "Address", TextRoleKind::ListBody) > 0
        && text_count_of(&rig.last, ADDRESS, TextRoleKind::ListBody) > 0
}

#[test]
fn a_real_tap_flips_the_knob_at_once_and_asks_the_app_exactly_once_without_touching_settings() {
    let mut rig = rig_on_debug_page();
    assert_eq!(knob(&rig), Some(0.0), "по умолчанию выключено");

    tap_row(&mut rig, "Share Scenes");
    rig.run(400);

    let effects = rig.effects();
    assert_eq!(sharing_requests(&effects), [SceneSharingSwitch::On]);
    assert!(settings_effects(&effects).is_empty(), "это не настройка: {effects:?}");
    assert_eq!(knob(&rig), Some(1.0), "ручка встала сама, снимок и факт не нужны");
    assert!(!address_is_drawn(&rig), "пока приложение не ответило, адреса нет");
    assert_eq!(
        footnote_under_the_switch(&rig),
        crate::settings_page::DebugSettingsText::default().scene_sharing_starting_footnote
    );

    tap_row(&mut rig, "Share Scenes");
    rig.run(400);

    assert_eq!(sharing_requests(&rig.effects()), [SceneSharingSwitch::Off]);
    assert_eq!(knob(&rig), Some(0.0));
}

#[test]
fn the_address_row_appears_with_ready_and_goes_away_with_every_other_status() {
    let mut rig = rig_on_debug_page();
    tap_row(&mut rig, "Share Scenes");
    rig.run(100);
    let text = crate::settings_page::DebugSettingsText::default();

    rig.act(ready());
    rig.run(100);
    assert!(
        address_is_drawn(&rig),
        "готово: строка «Address» со значением нарисована"
    );
    assert_eq!(footnote_under_the_switch(&rig), text.scene_sharing_ready_footnote);

    let others = [
        (SceneSharingStatus::Starting, &text.scene_sharing_starting_footnote),
        (SceneSharingStatus::NoNetwork, &text.scene_sharing_no_network_footnote),
        (SceneSharingStatus::Failed, &text.scene_sharing_failed_footnote),
    ];
    for (status, expected_footnote) in others {
        rig.act(ready());
        rig.act(ScreenAction::SceneSharingStatusChanged(status.clone()));
        rig.run(100);
        assert!(!address_is_drawn(&rig), "{status:?}: адреса нет");
        assert_eq!(&footnote_under_the_switch(&rig), expected_footnote, "{status:?}");
        assert_eq!(knob(&rig), Some(1.0), "{status:?}: факт тумблер не трогает");
    }
}

#[test]
fn a_late_ready_after_switching_off_does_not_flip_the_knob_back_or_show_the_address() {
    let mut rig = rig_on_debug_page();
    tap_row(&mut rig, "Share Scenes");
    rig.act(ready());
    rig.run(100);
    assert!(address_is_drawn(&rig));
    tap_row(&mut rig, "Share Scenes");
    rig.run(400);
    rig.effects();

    rig.act(ready());
    rig.run(400);

    assert_eq!(knob(&rig), Some(0.0), "тумблер остался выключенным");
    assert!(!address_is_drawn(&rig), "адреса на выключенном нет");
    assert_eq!(
        footnote_under_the_switch(&rig),
        crate::settings_page::DebugSettingsText::default().scene_sharing_off_footnote
    );
    assert!(sharing_requests(&rig.effects()).is_empty(), "факт запросов не рождает");
}

#[test]
fn the_switch_stays_on_after_the_page_is_closed_and_opened_again() {
    let mut rig = rig_on_debug_page();
    tap_row(&mut rig, "Share Scenes");
    rig.act(ready());
    rig.run(100);

    // Назад к главной и к камере.
    for _ in 0..2 {
        rig.act(ScreenAction::SettingsBackRequested);
        rig.run(700);
    }
    assert_eq!(route_current(&rig), None);
    rig.effects();
    open_settings_page(&mut rig);
    scroll_to_bottom(&mut rig);
    tap_row(&mut rig, "Debug");
    rig.run(700);

    assert_eq!(knob(&rig), Some(1.0), "до закрытия приложения тумблер живёт");
    assert!(address_is_drawn(&rig));
    assert!(
        sharing_requests(&rig.effects()).is_empty(),
        "повторное открытие службу не дёргает"
    );
}

#[test]
fn a_new_settings_snapshot_does_not_reset_the_sharing_switch() {
    let mut rig = rig_on_debug_page();
    tap_row(&mut rig, "Share Scenes");
    rig.run(100);

    rig.act(settings_facts(|settings| {
        settings.debug.raw_scene = settings_contract::RawSceneSwitch::On
    }));
    rig.run(400);

    assert_eq!(knob(&rig), Some(1.0));
}

#[test]
fn rebuilding_the_page_after_the_footnote_changes_keeps_the_scroll_position() {
    let mut rig = rig_on_debug_page();
    // Листаем страницу вниз на небольшой шаг: «Share Scenes» остаётся на экране.
    let from = Point::new(220.0, 600.0);
    rig.drag(from, Point::new(from.x, from.y - 60.0), 120);
    rig.run(1_500);
    let before = rig.screen.settings_scroll_offset(now(&rig)).expect("страница");
    assert!(before > 5.0, "страница сдвинута: {before}");

    tap_row(&mut rig, "Share Scenes");
    rig.run(400);

    // Допуск 5 pt: касание строки чуть сдвигает хвост инерции броска; сброс страницы наверх дал бы ~300 pt.
    let after = rig.screen.settings_scroll_offset(now(&rig)).expect("страница");
    assert!(
        (after - before).abs() < 5.0,
        "прокрутка сохранилась: было {before}, стало {after}"
    );
    assert_eq!(knob(&rig), Some(1.0));
}
