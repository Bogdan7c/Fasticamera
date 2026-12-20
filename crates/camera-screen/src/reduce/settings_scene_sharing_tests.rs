//! Тумблер «Share Scenes» в редьюсере (`sim-04b`): одно нажатие — один эффект с нужным положением, правило гонки
//! «выбор человека против факта приложения», отказ вне страницы `Debug`, независимость от настроек.

use settings_contract::RawSceneSwitch;

use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::settings_view::{ClearTarget, SceneSharingStatus, SceneSharingSwitch, SceneSharingView, SettingsPage};
use crate::test_support::{Screen, at_ms, settings_facts};
use crate::tools::ToolId;

const ADDRESS: &str = "192.168.50.10:47110";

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

fn ready() -> SceneSharingStatus {
    SceneSharingStatus::Ready {
        address: ADDRESS.to_owned(),
    }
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

fn switch_of(screen: &Screen) -> SceneSharingSwitch {
    screen.state.settings_view().scene_sharing().switch()
}

#[test]
fn a_tap_orders_exactly_one_request_with_the_new_position_and_flips_the_switch_at_once() {
    let mut screen = screen_on_debug_page();

    let on = screen.step(ScreenAction::SceneSharingTapped);

    assert_eq!(on.outcome, ActionOutcome::Applied);
    assert_eq!(sharing_requests(&on.effects), [SceneSharingSwitch::On]);
    assert_eq!(
        switch_of(&screen),
        SceneSharingSwitch::On,
        "тумблер сменился сразу, без факта"
    );
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::Starting
    );
    assert_eq!(
        on.effects,
        [Effect::SetSceneSharing(SceneSharingSwitch::On)],
        "кроме просьбы приложению ничего: хаптики у тумблеров настроек нет"
    );

    let off = screen.step(ScreenAction::SceneSharingTapped);

    assert_eq!(sharing_requests(&off.effects), [SceneSharingSwitch::Off]);
    assert_eq!(switch_of(&screen), SceneSharingSwitch::Off);
}

#[test]
fn the_tap_is_not_a_setting_and_leaves_the_snapshot_and_the_other_switches_alone() {
    let mut screen = screen_on_debug_page();
    screen.step(settings_facts(|settings| settings.debug.raw_scene = RawSceneSwitch::On));
    let snapshot_before = screen.state.settings_view().snapshot().cloned();

    let tapped = screen.step(ScreenAction::SceneSharingTapped);

    assert!(
        !tapped
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::Settings(_) | Effect::RememberShooting(_))),
        "раздача — состояние экрана, а не настройка: {:?}",
        tapped.effects
    );
    assert_eq!(screen.state.settings_view().snapshot().cloned(), snapshot_before);
}

#[test]
fn a_tap_outside_the_debug_page_is_rejected_and_changes_nothing() {
    for open_page in [None, Some(SettingsPage::Main)] {
        let mut screen = Screen::ready();
        if let Some(page) = open_page {
            screen.step(ScreenAction::Tick(at_ms(0)));
            screen.step(ScreenAction::ControlsMenuOpenRequested);
            screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
            assert_eq!(page, SettingsPage::Main);
        }

        let tapped = screen.step(ScreenAction::SceneSharingTapped);

        assert_eq!(
            tapped.outcome,
            ActionOutcome::Rejected(Rejection::SettingsPageClosed),
            "страница {open_page:?}"
        );
        assert!(tapped.effects.is_empty(), "{open_page:?}: {:?}", tapped.effects);
        assert_eq!(switch_of(&screen), SceneSharingSwitch::Off);
    }
}

#[test]
fn the_apps_fact_shows_the_address_but_never_moves_the_switch() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::SceneSharingTapped);

    let starting = screen.step(ScreenAction::SceneSharingStatusChanged(SceneSharingStatus::Starting));
    assert_eq!(starting.outcome, ActionOutcome::Applied);
    let ready_fact = screen.step(ScreenAction::SceneSharingStatusChanged(ready()));

    assert_eq!(ready_fact.outcome, ActionOutcome::Applied);
    assert!(ready_fact.effects.is_empty(), "факт эффектов не рождает");
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::Ready { address: ADDRESS }
    );
    for status in [
        SceneSharingStatus::Failed,
        SceneSharingStatus::NoNetwork,
        SceneSharingStatus::Off,
    ] {
        screen.step(ScreenAction::SceneSharingStatusChanged(status));
        assert_eq!(
            switch_of(&screen),
            SceneSharingSwitch::On,
            "факт не отщёлкивает тумблер"
        );
    }
}

#[test]
fn a_late_fact_of_the_old_state_after_switching_off_is_dropped_and_the_switch_stays_off() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::SceneSharingTapped);
    screen.step(ScreenAction::SceneSharingStatusChanged(ready()));
    screen.step(ScreenAction::SceneSharingTapped);

    let late = screen.step(ScreenAction::SceneSharingStatusChanged(ready()));

    assert_eq!(
        late.outcome,
        ActionOutcome::NoChange(NoChangeReason::StaleSceneSharingFact)
    );
    assert_eq!(switch_of(&screen), SceneSharingSwitch::Off);
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::Off
    );
}

#[test]
fn off_from_the_app_while_the_switch_is_off_is_normal_and_changes_nothing() {
    let mut screen = screen_on_debug_page();
    let before = screen.state.settings_view().scene_sharing().clone();

    let confirmed = screen.step(ScreenAction::SceneSharingStatusChanged(SceneSharingStatus::Off));

    assert!(matches!(confirmed.outcome, ActionOutcome::NoChange(_)));
    assert!(confirmed.effects.is_empty());
    assert_eq!(screen.state.settings_view().scene_sharing(), &before);
}

#[test]
fn a_repeated_fact_changes_nothing() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::SceneSharingTapped);
    screen.step(ScreenAction::SceneSharingStatusChanged(ready()));

    let again = screen.step(ScreenAction::SceneSharingStatusChanged(ready()));

    assert_eq!(again.outcome, ActionOutcome::NoChange(NoChangeReason::ValueUnchanged));
}

#[test]
fn the_switch_survives_closing_and_reopening_settings_without_a_new_request() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::SceneSharingTapped);
    screen.step(ScreenAction::SceneSharingStatusChanged(ready()));

    screen.step(ScreenAction::SettingsBackRequested);
    let closed = screen.step(ScreenAction::SettingsBackRequested);
    assert!(
        sharing_requests(&closed.effects).is_empty(),
        "закрытие страницы службу не трогает"
    );
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(ToolId::Settings));
    let reopened = screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Debug));

    assert!(sharing_requests(&reopened.effects).is_empty());
    assert_eq!(switch_of(&screen), SceneSharingSwitch::On);
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::Ready { address: ADDRESS }
    );
}

#[test]
fn a_fact_is_accepted_while_settings_are_closed() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::SceneSharingTapped);
    screen.step(ScreenAction::SettingsBackRequested);
    screen.step(ScreenAction::SettingsBackRequested);

    let fact = screen.step(ScreenAction::SceneSharingStatusChanged(SceneSharingStatus::NoNetwork));

    assert_eq!(fact.outcome, ActionOutcome::Applied);
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::NoNetwork
    );
}

#[test]
fn touching_the_switch_cancels_an_armed_clear_row() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::ClearScenesTapped);
    assert!(
        screen
            .state
            .settings_view()
            .clear_confirmation()
            .is_armed_for(ClearTarget::Scenes)
    );

    screen.step(ScreenAction::SceneSharingTapped);

    assert!(
        !screen.state.settings_view().clear_confirmation().is_armed(),
        "«Tap Again to Clear» не должно висеть на строке, которую человек уже не трогает"
    );
}

#[test]
fn a_restored_switch_shows_on_without_any_request_and_then_takes_the_facts() {
    let mut screen = screen_on_debug_page();

    let restored = screen.step(ScreenAction::SceneSharingSwitchRestored(SceneSharingSwitch::On));

    assert_eq!(restored.outcome, ActionOutcome::Applied);
    assert!(
        sharing_requests(&restored.effects).is_empty(),
        "приложение положение уже знает: второй запуск службы не просим"
    );
    assert_eq!(switch_of(&screen), SceneSharingSwitch::On);
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::Starting
    );

    screen.step(ScreenAction::SceneSharingStatusChanged(ready()));
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::Ready { address: ADDRESS },
        "после восстановления факт приложения принимается"
    );
}

#[test]
fn restoring_the_position_the_screen_already_has_changes_nothing() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::SceneSharingTapped);
    screen.step(ScreenAction::SceneSharingStatusChanged(ready()));

    let repeated = screen.step(ScreenAction::SceneSharingSwitchRestored(SceneSharingSwitch::On));

    assert_eq!(
        repeated.outcome,
        ActionOutcome::NoChange(NoChangeReason::ValueUnchanged)
    );
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::Ready { address: ADDRESS },
        "повтор не стирает уже принятый адрес"
    );
}

#[test]
fn restoring_off_after_on_switches_the_toggle_off_and_forgets_the_address() {
    let mut screen = screen_on_debug_page();
    screen.step(ScreenAction::SceneSharingTapped);
    screen.step(ScreenAction::SceneSharingStatusChanged(ready()));

    let restored = screen.step(ScreenAction::SceneSharingSwitchRestored(SceneSharingSwitch::Off));

    assert_eq!(restored.outcome, ActionOutcome::Applied);
    assert_eq!(switch_of(&screen), SceneSharingSwitch::Off);
    assert_eq!(
        screen.state.settings_view().scene_sharing().view(),
        SceneSharingView::Off
    );
}
