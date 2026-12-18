//! Подтверждение очистки журналов в редьюсере (FR19): одно касание намерения не рождает, второе — рождает,
//! взвод снимается сроком, уходом со страницы и касанием другого пункта.

use settings_contract::{FlightRecorderSwitch, SettingChange};

use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, Rejection};
use crate::settings_view::{ClearTarget, SettingsPage};
use crate::test_support::{Screen, at_ms};
use crate::tools::ToolId;

/// Экран с открытой страницей `Debug` на момент `0 мс`.
fn screen_on_debug_page() -> Screen {
    let mut screen = Screen::ready();
    screen.step(ScreenAction::Tick(at_ms(0)));
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    let pushed = screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Debug));
    assert_eq!(pushed.outcome, ActionOutcome::Applied);
    screen
}

fn clears(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::ClearFlightRecorderJournals))
        .count()
}

#[test]
fn the_first_tap_arms_and_sends_nothing_to_the_owner_and_the_second_sends_one_clear() {
    let mut screen = screen_on_debug_page();

    let first = screen.step(ScreenAction::ClearJournalsTapped);
    assert_eq!(first.outcome, ActionOutcome::Applied);
    assert_eq!(clears(&first.effects), 0, "первое касание очистку не заказывает");
    assert!(
        screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Journals)
    );

    let second = screen.step(ScreenAction::ClearJournalsTapped);
    assert_eq!(clears(&second.effects), 1, "второе касание заказывает очистку");
    assert!(
        !screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Journals),
        "после подтверждения взвода нет"
    );

    let third = screen.step(ScreenAction::ClearJournalsTapped);
    assert_eq!(clears(&third.effects), 0, "третье касание снова только взводит");
    assert!(
        screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Journals)
    );
}

#[test]
fn the_window_from_the_screen_config_decides_whether_the_second_tap_counts() {
    let mut screen = screen_on_debug_page();
    let window_ms = i64::from(screen.config.settings_page.clear_journals_confirm_ms);
    screen.step(ScreenAction::ClearJournalsTapped);

    // Пока срок не вышел, взвод держится.
    screen.step(ScreenAction::Tick(at_ms(window_ms - 1)));
    assert!(
        screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Journals)
    );

    // Срок вышел — взвод снят, второе касание уже не подтверждает.
    screen.step(ScreenAction::Tick(at_ms(window_ms)));
    assert!(
        !screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Journals)
    );
    let late = screen.step(ScreenAction::ClearJournalsTapped);
    assert_eq!(
        clears(&late.effects),
        0,
        "опоздавшее второе касание очистку не заказывает"
    );
}

#[test]
fn leaving_the_page_or_touching_another_row_cancels_the_armed_clear() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::ClearJournalsTapped);
    screen.step(ScreenAction::SettingChangeRequested(SettingChange::FlightRecorder(
        FlightRecorderSwitch::On,
    )));
    assert!(
        !screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Journals),
        "касание тумблера отменило очистку"
    );

    screen.step(ScreenAction::ClearJournalsTapped);
    screen.step(ScreenAction::SettingsBackRequested);
    assert!(
        !screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Journals),
        "уход со страницы отменил очистку"
    );
}

#[test]
fn a_clear_tap_outside_the_debug_page_is_rejected_and_arms_nothing() {
    let mut screen = Screen::ready();
    let closed = screen.step(ScreenAction::ClearJournalsTapped);
    assert_eq!(closed.outcome, ActionOutcome::Rejected(Rejection::SettingsPageClosed));

    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    let on_main = screen.step(ScreenAction::ClearJournalsTapped);
    assert_eq!(on_main.outcome, ActionOutcome::Rejected(Rejection::SettingsPageClosed));
    assert!(
        !screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Journals)
    );
    assert_eq!(clears(&on_main.effects), 0);
}
