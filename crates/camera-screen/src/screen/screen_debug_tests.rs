//! Раздел «Debug» на живом экране (план `flight-recorder`, FR16–FR19): настоящие касания → сцена → список рисования.
//! Проверяется то, что видит и делает человек: вход последней строкой главной страницы, тумблер, двойное касание
//! очистки и значок «Debug» над кадром.

use settings_contract::{FlightRecorderSwitch, SettingChange};
use ui_kit::tokens::TextRoleKind;

use super::{open_settings_page, route_current, scroll_to_bottom, settings_effects, shows, tap_row};
use crate::effect::Effect;
use crate::screen::test_rig::*;
use crate::settings_view::SettingsPage;
use crate::test_support::{debug_badge_fact, settings_facts};

/// Эффекты очистки в пачке эффектов (сколько раз приложению велено чистить журналы).
fn clear_requests(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::ClearFlightRecorderJournals))
        .count()
}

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

#[test]
fn the_debug_entry_is_the_last_row_of_the_main_page_below_advanced() {
    let mut rig = Rig::new();
    open_settings_page(&mut rig);
    scroll_to_bottom(&mut rig);

    let advanced = rig.screen.settings_row_frame("Advanced").expect("строка Advanced");
    let debug = rig.screen.settings_row_frame("Debug").expect("строка Debug");
    assert!(
        debug.min_y() > advanced.max_y() - 0.5,
        "«Debug» стоит ниже «Advanced» ({debug:?} против {advanced:?})"
    );
    let content = rig.screen.settings_page_content().expect("страница построена");
    let last_group = content.groups.last().expect("группы есть");
    assert_eq!(last_group.rows.len(), 1);
    assert_eq!(
        last_group.rows[0].label, "Debug",
        "«Debug» — последняя строка главной (FR16)"
    );
}

#[test]
fn the_debug_page_shows_the_switch_and_the_clear_row_and_the_switch_asks_the_owner() {
    let mut rig = Rig::new();
    open_debug_page(&mut rig);

    assert!(
        shows(&rig.last, "Flight Recorder", TextRoleKind::ListBody),
        "тумблер журнала"
    );
    assert_eq!(
        rig.screen.settings_knob_progress("Flight Recorder", ms(rig.now_ms)),
        Some(0.0),
        "по умолчанию журнал выключен"
    );
    assert!(
        shows(&rig.last, "RAW Scene", TextRoleKind::ListBody),
        "тумблер сцены сразу после журнала"
    );
    rig.effects();

    tap_row(&mut rig, "Flight Recorder");

    assert_eq!(
        settings_effects(&rig.effects()),
        [SettingChange::FlightRecorder(FlightRecorderSwitch::On)],
        "касание тумблера просит владельца включить журнал"
    );

    // Строки очистки ниже первого экрана: до них страницу листают пальцем.
    scroll_to_bottom(&mut rig);
    assert!(
        shows(&rig.last, "Clear Journals", TextRoleKind::ListBody),
        "строка очистки журналов"
    );
    assert!(
        shows(&rig.last, "Clear Scenes", TextRoleKind::ListBody),
        "строка очистки сцен"
    );
}

#[test]
fn clearing_journals_needs_two_taps_and_the_first_one_only_changes_the_row_label() {
    let mut rig = Rig::new();
    open_debug_page(&mut rig);
    // Слоёв стало семь: строка очистки ниже первого экрана, до неё страницу листают пальцем.
    scroll_to_bottom(&mut rig);
    rig.effects();

    tap_row(&mut rig, "Clear Journals");

    assert_eq!(clear_requests(&rig.effects()), 0, "одно касание очистку не заказывает");
    assert!(
        shows(&rig.last, "Tap Again to Clear", TextRoleKind::ListBody),
        "строка просит подтвердить"
    );
    assert!(!shows(&rig.last, "Clear Journals", TextRoleKind::ListBody));

    tap_row(&mut rig, "Tap Again to Clear");

    assert_eq!(
        clear_requests(&rig.effects()),
        1,
        "второе касание заказывает очистку ровно один раз"
    );
    assert!(
        shows(&rig.last, "Clear Journals", TextRoleKind::ListBody),
        "строка вернулась в покой"
    );
    assert!(!shows(&rig.last, "Tap Again to Clear", TextRoleKind::ListBody));
}

#[test]
fn a_forgotten_first_tap_expires_and_the_next_tap_only_arms_again() {
    let mut rig = Rig::new();
    open_debug_page(&mut rig);
    scroll_to_bottom(&mut rig);
    rig.effects();
    tap_row(&mut rig, "Clear Journals");
    assert!(shows(&rig.last, "Tap Again to Clear", TextRoleKind::ListBody));

    // Срок из конфига страницы (3 с по умолчанию) прошёл: взвод снят сам.
    rig.run(3_500);
    assert!(
        shows(&rig.last, "Clear Journals", TextRoleKind::ListBody),
        "подпись вернулась сама"
    );
    rig.effects();

    tap_row(&mut rig, "Clear Journals");

    assert_eq!(
        clear_requests(&rig.effects()),
        0,
        "после срока касание снова только взводит"
    );
}

/// Группа «Debug» с одним переключённым тумблером журнала.
fn journal_switched(switch: FlightRecorderSwitch) -> settings_contract::DebugSettings {
    settings_contract::DebugSettings {
        flight_recorder: switch,
        ..settings_contract::DebugSettings::default()
    }
}

#[test]
fn the_debug_badge_follows_the_app_fact_and_sits_in_the_top_service_zone() {
    let mut rig = Rig::new();
    rig.run(100);
    assert!(
        !shows(&rig.last, "Debug", TextRoleKind::Caption),
        "журнал выключен — значка нет"
    );

    rig.act(debug_badge_fact(journal_switched(FlightRecorderSwitch::On)));
    rig.run(100);
    let badges = texts_of(&rig.last, "Debug", TextRoleKind::Caption);
    assert_eq!(badges.len(), 1, "журнал включён — один значок «Debug»");
    let badge = &badges[0];
    // Значок выше ряда значков над кадром (центр ряда EV/RAW ≈ 103 pt) и по центру экрана.
    assert!(
        badge.transform.ty < px(60.0),
        "значок в верхней служебной зоне: y = {} px",
        badge.transform.ty
    );
    // Текст стоит от левого края прогона: центр пилюли = левый край + половина ширины подписи.
    let center_x_px = badge.transform.tx + badge.run.advance_px * 0.5;
    assert!(
        near(center_x_px, px(220.0), px(2.0)),
        "значок по центру экрана: x = {center_x_px} px"
    );

    rig.act(debug_badge_fact(journal_switched(FlightRecorderSwitch::Off)));
    rig.run(100);
    assert!(
        !shows(&rig.last, "Debug", TextRoleKind::Caption),
        "журнал выключили — значок ушёл"
    );
}

#[test]
fn the_badge_is_not_drawn_under_the_settings_page_which_covers_the_camera() {
    let mut rig = Rig::new();
    rig.act(debug_badge_fact(journal_switched(FlightRecorderSwitch::On)));
    rig.run(100);
    assert_eq!(text_count_of(&rig.last, "Debug", TextRoleKind::Caption), 1);

    open_settings_page(&mut rig);

    assert_eq!(
        text_count_of(&rig.last, "Debug", TextRoleKind::Caption),
        0,
        "страница настроек непрозрачна и не рисует значок камеры"
    );
}

#[test]
fn the_badge_follows_the_effective_value_the_app_reports_not_the_choice_in_the_snapshot() {
    // Закреп запуска «raw_scene on», выбор человека «выкл»: приложение говорит «показать», снимок говорит «выкл».
    let mut pinned_on = Rig::new();
    pinned_on.act(settings_facts(|s| {
        s.debug.raw_scene = settings_contract::RawSceneSwitch::Off
    }));
    pinned_on.act(debug_badge_fact(settings_contract::DebugSettings {
        raw_scene: settings_contract::RawSceneSwitch::On,
        ..settings_contract::DebugSettings::default()
    }));
    pinned_on.run(100);
    assert_eq!(
        text_count_of(&pinned_on.last, "Debug", TextRoleKind::Caption),
        1,
        "закреп включил сцену — значок нарисован, хотя снимок его не просит"
    );

    // Закреп «raw_scene off», выбор человека «вкл»: значок скрыт — закреп сильнее выбора, а не «снимок ИЛИ закреп».
    let mut pinned_off = Rig::new();
    pinned_off.act(settings_facts(|s| {
        s.debug.raw_scene = settings_contract::RawSceneSwitch::On
    }));
    pinned_off.act(debug_badge_fact(settings_contract::DebugSettings::default()));
    pinned_off.run(100);
    assert_eq!(
        text_count_of(&pinned_off.last, "Debug", TextRoleKind::Caption),
        0,
        "закреп выключил сцену — значка нет, хотя выбор человека «вкл»"
    );
}

#[test]
fn without_a_word_from_the_app_the_badge_is_not_drawn_even_if_the_snapshot_asks_for_it() {
    let mut rig = Rig::new();
    rig.act(settings_facts(|s| s.debug.flight_recorder = FlightRecorderSwitch::On));
    rig.run(100);

    assert_eq!(
        text_count_of(&rig.last, "Debug", TextRoleKind::Caption),
        0,
        "решение о значке принимает приложение: до его слова значка нет"
    );
}
