//! Подтверждение очистки сцен в редьюсере (`sim-04`): двойное касание «Clear Scenes», общий взвод с «Clear Journals»
//! (ожидать подтверждения может только одна строка), срок, уход со страницы.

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

fn scene_clears(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::ClearRawScenes))
        .count()
}

fn journal_clears(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::ClearFlightRecorderJournals))
        .count()
}

fn armed_for(screen: &Screen, target: ClearTarget) -> bool {
    screen.state.settings_view().clear_confirmation().is_armed_for(target)
}

#[test]
fn the_second_tap_on_clear_scenes_orders_exactly_one_scene_clear_and_never_a_journal_clear() {
    let mut screen = screen_on_debug_page();

    let first = screen.step(ScreenAction::ClearScenesTapped);
    assert_eq!(first.outcome, ActionOutcome::Applied);
    assert_eq!(scene_clears(&first.effects), 0, "первое касание очистку не заказывает");
    assert!(armed_for(&screen, ClearTarget::Scenes));
    assert!(!armed_for(&screen, ClearTarget::Journals));

    let second = screen.step(ScreenAction::ClearScenesTapped);
    assert_eq!(
        scene_clears(&second.effects),
        1,
        "второе касание заказывает очистку сцен"
    );
    assert_eq!(journal_clears(&second.effects), 0, "журналы не тронуты");
    assert!(!screen.state.settings_view().clear_confirmation().is_armed());

    let third = screen.step(ScreenAction::ClearScenesTapped);
    assert_eq!(scene_clears(&third.effects), 0, "третье касание снова только взводит");
    assert!(armed_for(&screen, ClearTarget::Scenes));
}

#[test]
fn tapping_the_other_clear_row_moves_the_arming_instead_of_confirming() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::ClearScenesTapped);
    assert!(armed_for(&screen, ClearTarget::Scenes));

    let other = screen.step(ScreenAction::ClearJournalsTapped);

    assert_eq!(
        journal_clears(&other.effects),
        0,
        "касание другой строки подтверждением не считается"
    );
    assert_eq!(scene_clears(&other.effects), 0);
    assert!(armed_for(&screen, ClearTarget::Journals), "взвод переехал на журналы");
    assert!(
        !armed_for(&screen, ClearTarget::Scenes),
        "сцены больше не ждут подтверждения"
    );

    // И обратно: подтверждение журналов теперь честное, сцены остаются нетронутыми.
    let confirm = screen.step(ScreenAction::ClearJournalsTapped);
    assert_eq!(journal_clears(&confirm.effects), 1);
    assert_eq!(scene_clears(&confirm.effects), 0);
}

#[test]
fn the_window_from_the_screen_config_expires_the_scenes_arming_too() {
    let mut screen = screen_on_debug_page();
    let window_ms = i64::from(screen.config.settings_page.clear_journals_confirm_ms);
    screen.step(ScreenAction::ClearScenesTapped);

    screen.step(ScreenAction::Tick(at_ms(window_ms - 1)));
    assert!(armed_for(&screen, ClearTarget::Scenes), "срок ещё не вышел");

    screen.step(ScreenAction::Tick(at_ms(window_ms)));
    assert!(!armed_for(&screen, ClearTarget::Scenes), "срок вышел — взвод снят");
    let late = screen.step(ScreenAction::ClearScenesTapped);
    assert_eq!(
        scene_clears(&late.effects),
        0,
        "опоздавшее второе касание очистку не заказывает"
    );
}

#[test]
fn leaving_the_page_or_touching_another_row_cancels_an_armed_scenes_clear() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::ClearScenesTapped);
    screen.step(ScreenAction::SettingChangeRequested(
        settings_contract::SettingChange::DebugRawScene(settings_contract::RawSceneSwitch::On),
    ));
    assert!(
        !screen.state.settings_view().clear_confirmation().is_armed(),
        "касание тумблера отменило очистку"
    );

    screen.step(ScreenAction::ClearScenesTapped);
    screen.step(ScreenAction::SettingsBackRequested);
    assert!(
        !screen.state.settings_view().clear_confirmation().is_armed(),
        "уход со страницы отменил очистку"
    );
}

#[test]
fn a_clear_scenes_tap_outside_the_debug_page_is_rejected_and_arms_nothing() {
    let mut screen = Screen::ready();
    let closed = screen.step(ScreenAction::ClearScenesTapped);
    assert_eq!(closed.outcome, ActionOutcome::Rejected(Rejection::SettingsPageClosed));
    assert!(!screen.state.settings_view().clear_confirmation().is_armed());
    assert_eq!(scene_clears(&closed.effects), 0);
}
