//! Страница `Debug` на живом экране (`sim-04`): тумблер «RAW Scene» и двойное касание «Clear Scenes» настоящими
//! касаниями → сцена → список рисования.

use settings_contract::{RawSceneSwitch, ReferenceFramesSwitch, SettingChange};
use ui_kit::tokens::TextRoleKind;

use super::{open_settings_page, route_current, scroll_to_bottom, settings_effects, shows, tap_row};
use crate::effect::Effect;
use crate::screen::test_rig::*;
use crate::settings_view::SettingsPage;

/// Открывает страницу `Debug` настоящими касаниями: шторка → «Settings» → прокрутка → строка «Debug».
fn open_debug_page(rig: &mut Rig) {
    open_settings_page(rig);
    scroll_to_bottom(rig);
    tap_row(rig, "Debug");
    assert_eq!(
        route_current(rig),
        Some(SettingsPage::Debug),
        "страница Debug открылась"
    );
}

fn count_of(effects: &[Effect], wanted: &Effect) -> usize {
    effects.iter().filter(|effect| *effect == wanted).count()
}

#[test]
fn the_raw_scene_switch_asks_the_owner_to_turn_the_scene_on() {
    let mut rig = Rig::new();
    open_debug_page(&mut rig);
    assert_eq!(
        rig.screen.settings_knob_progress("RAW Scene", ms(rig.now_ms)),
        Some(0.0),
        "по умолчанию видео пишется как обычно"
    );
    rig.effects();

    tap_row(&mut rig, "RAW Scene");

    assert_eq!(
        settings_effects(&rig.effects()),
        [SettingChange::DebugRawScene(RawSceneSwitch::On)],
        "касание тумблера просит владельца включить сцену"
    );
}

#[test]
fn the_reference_frames_switch_asks_the_owner_to_save_reference_frames() {
    let mut rig = Rig::new();
    open_debug_page(&mut rig);
    rig.effects();

    tap_row(&mut rig, "Reference Frames");

    assert_eq!(
        settings_effects(&rig.effects()),
        [SettingChange::DebugReferenceFrames(ReferenceFramesSwitch::On)],
        "касание тумблера просит только эталоны, сцену оно не включает"
    );
}

#[test]
fn clearing_scenes_needs_two_taps_and_orders_the_scene_clear_once() {
    let mut rig = Rig::new();
    open_debug_page(&mut rig);
    scroll_to_bottom(&mut rig);
    rig.effects();

    tap_row(&mut rig, "Clear Scenes");

    let first = rig.effects();
    assert_eq!(
        count_of(&first, &Effect::ClearRawScenes),
        0,
        "одно касание очистку не заказывает"
    );
    assert!(
        shows(&rig.last, "Tap Again to Clear", TextRoleKind::ListBody),
        "строка просит подтвердить"
    );
    assert!(
        shows(&rig.last, "Clear Journals", TextRoleKind::ListBody),
        "строка журналов осталась в покое"
    );
    assert!(!shows(&rig.last, "Clear Scenes", TextRoleKind::ListBody));

    tap_row(&mut rig, "Tap Again to Clear");

    let second = rig.effects();
    assert_eq!(
        count_of(&second, &Effect::ClearRawScenes),
        1,
        "второе касание заказывает очистку ровно один раз"
    );
    assert_eq!(
        count_of(&second, &Effect::ClearFlightRecorderJournals),
        0,
        "журналы не тронуты"
    );
    assert!(
        shows(&rig.last, "Clear Scenes", TextRoleKind::ListBody),
        "строка вернулась в покой"
    );
    assert!(!shows(&rig.last, "Tap Again to Clear", TextRoleKind::ListBody));
}
