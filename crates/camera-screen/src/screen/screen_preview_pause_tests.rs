//! Пауза превью ради раздачи на живом экране (FR106): настоящие касания по строке «Pause Preview», надпись «Preview
//! paused / Sharing scenes» по центру кадра, вид затвора и отказ касанию затвора.

use settings_contract::{PausePreviewSwitch, SettingChange};
use ui_kit::tokens::TextRoleKind;

use super::{open_settings_page, route_current, scroll_to_bottom, settings_effects, tap_row};
use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::facts::{CameraFacts, CameraPresence, UnavailableReason};
use crate::outcome::Rejection;
use crate::screen::test_rig::*;
use crate::settings_view::{SceneSharingSwitch, SettingsPage};

const TITLE: &str = "Preview paused";
const REASON: &str = "Sharing scenes";

fn drawn(rig: &Rig, text: &str) -> usize {
    text_count_of(&rig.last, text, TextRoleKind::MenuItem)
}

/// Раздача включена и тумблер действует: приложение сообщило оба факта, камера свободна.
fn ask_for_pause(rig: &mut Rig) {
    rig.act(ScreenAction::SceneSharingSwitchRestored(SceneSharingSwitch::On));
    rig.act(ScreenAction::PausePreviewFactChanged(PausePreviewSwitch::On));
    rig.run(300);
}

fn open_debug_page(rig: &mut Rig) {
    open_settings_page(rig);
    scroll_to_bottom(rig);
    tap_row(rig, "Debug");
    rig.run(700);
    assert_eq!(route_current(rig), Some(SettingsPage::Debug));
    rig.effects();
}

#[test]
fn the_notice_shows_two_centered_lines_while_paused_and_goes_with_each_reason() {
    let mut rig = Rig::new();
    rig.run(300);
    assert_eq!(drawn(&rig, TITLE) + drawn(&rig, REASON), 0, "камера живая: надписи нет");

    ask_for_pause(&mut rig);

    let title = texts_of(&rig.last, TITLE, TextRoleKind::MenuItem);
    let reason = texts_of(&rig.last, REASON, TextRoleKind::MenuItem);
    assert_eq!((title.len(), reason.len()), (1, 1), "по одной строке каждого текста");
    let pitch_px = px(rig.screen.config.widgets.overlay.notice_line_pitch_pt);
    assert!(
        near(reason[0].transform.ty - title[0].transform.ty, pitch_px, 0.01),
        "вторая строка ниже первой на шаг конфига"
    );
    let frame_center_y = px(rig.frame_center().y);
    let middle_of_baselines = (reason[0].transform.ty + title[0].transform.ty) / 2.0;
    let cap_shift = title[0].run.cap_height_px * 0.5;
    assert!(
        near(middle_of_baselines, frame_center_y + cap_shift, 0.5),
        "блок из двух строк стоит по центру кадра"
    );
    let frame_center_x = px(rig.frame_center().x);
    for (item, run) in [(&title[0], &title[0].run), (&reason[0], &reason[0].run)] {
        assert!(
            near(item.transform.tx + run.advance_px * 0.5, frame_center_x, 0.5),
            "строка по центру кадра по горизонтали"
        );
    }

    rig.act(ScreenAction::SceneSharingSwitchRestored(SceneSharingSwitch::Off));
    rig.run(300);
    assert_eq!(
        drawn(&rig, TITLE) + drawn(&rig, REASON),
        0,
        "раздачу выключили: надпись ушла"
    );

    ask_for_pause(&mut rig);
    assert_eq!(drawn(&rig, TITLE), 1);
    rig.act(ScreenAction::PausePreviewFactChanged(PausePreviewSwitch::Off));
    rig.run(300);
    assert_eq!(
        drawn(&rig, TITLE) + drawn(&rig, REASON),
        0,
        "тумблер выключили: надпись ушла"
    );
}

#[test]
fn under_the_settings_page_the_view_does_not_change() {
    let mut rig = Rig::new();
    ask_for_pause(&mut rig);
    assert_eq!(drawn(&rig, TITLE), 1);

    open_settings_page(&mut rig);
    rig.run(700);

    assert_eq!(
        drawn(&rig, TITLE) + drawn(&rig, REASON),
        0,
        "под страницей надпись не рисуется"
    );
    assert!(rig.screen.state().is_settings_page_open());
}

#[test]
fn the_shutter_looks_unavailable_like_with_no_camera_and_a_tap_on_it_starts_nothing() {
    let mut live = Rig::new();
    live.run(300);
    let live_rings: Vec<_> = shutter_rings(&live.last).into_iter().cloned().collect();

    let mut unavailable = Rig::new();
    unavailable.act(ScreenAction::CameraFactsChanged(CameraFacts {
        presence: CameraPresence::Unavailable {
            reason: UnavailableReason::InUse,
        },
        ..CameraFacts::STARTING
    }));
    unavailable.run(300);
    let unavailable_rings: Vec<_> = shutter_rings(&unavailable.last).into_iter().cloned().collect();

    let mut paused = Rig::new();
    ask_for_pause(&mut paused);
    let paused_rings: Vec<_> = shutter_rings(&paused.last).into_iter().cloned().collect();

    assert_ne!(
        live_rings, unavailable_rings,
        "опорный вид «недоступно» отличается от живого"
    );
    assert_eq!(
        paused_rings, unavailable_rings,
        "под паузой затвор выглядит недоступным"
    );

    // Настоящее касание: недоступная кнопка его не принимает, снимка нет.
    paused.effects();
    let shutter = paused.shutter_center();
    paused.tap(shutter);
    paused.run(100);
    let effects = paused.effects();
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::Capture(_))),
        "снимок не запрошен: {effects:?}"
    );
    assert_eq!(paused.screen.state().shutter(), crate::shutter::ShutterState::Idle);

    // Действие, дошедшее в обход кнопки (окно между решением о паузе и сменой вида), получает явный отказ.
    let before = paused
        .screen
        .state()
        .rejections()
        .get(Rejection::PreviewPausedForSharing);
    paused.act(ScreenAction::ShutterTapped { at: ms(paused.now_ms) });
    assert_eq!(
        paused
            .screen
            .state()
            .rejections()
            .get(Rejection::PreviewPausedForSharing),
        before + 1,
        "охрана редьюсера отказала явно"
    );
    assert!(
        !paused
            .effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Capture(_))),
        "и снимка нет"
    );
}

#[test]
fn the_pause_row_on_the_debug_page_asks_the_owner_to_turn_the_pause_off() {
    let mut rig = Rig::new();
    open_debug_page(&mut rig);
    assert_eq!(
        rig.screen.settings_knob_progress("Pause Preview", ms(rig.now_ms)),
        Some(1.0),
        "по умолчанию пауза включена: ручка справа"
    );

    tap_row(&mut rig, "Pause Preview");

    assert_eq!(
        settings_effects(&rig.effects()),
        [SettingChange::DebugPausePreview(PausePreviewSwitch::Off)],
        "касание строки просит владельца выключить паузу"
    );
}
