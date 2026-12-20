//! Связь экрана с владельцем: что экран получает и когда. Владелец настоящий, сеть — петля.

use camera_screen::{SceneSharingStatus, SceneSharingSwitch, ScreenAction};

use super::screen_link::ScreenSharingLink;
use super::test_support::{SharingRig, wait_for_status};

fn statuses(actions: &[ScreenAction]) -> Vec<SceneSharingStatus> {
    actions
        .iter()
        .filter_map(|action| match action {
            ScreenAction::SceneSharingStatusChanged(status) => Some(status.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_new_screen_over_a_switched_off_owner_hears_nothing() {
    let rig = SharingRig::new("link-off");
    let mut link = ScreenSharingLink::new(rig.handle.clone());

    assert!(link.poll().is_empty(), "выключено: у экрана и так «выключено»");
    assert!(link.poll().is_empty(), "и на следующем кадре тоже");
}

#[test]
fn a_new_screen_over_a_running_owner_gets_the_switch_first_and_then_the_address() {
    let rig = SharingRig::new("link-restore");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();

    let mut link = ScreenSharingLink::new(rig.handle.clone());
    let actions = link.poll();

    assert_eq!(
        actions.first(),
        Some(&ScreenAction::SceneSharingSwitchRestored(SceneSharingSwitch::On)),
        "положение раньше факта: выключенный тумблер факт отбросил бы"
    );
    assert_eq!(
        statuses(&actions),
        vec![SceneSharingStatus::Ready {
            address: address.to_string()
        }]
    );
    assert!(link.poll().is_empty(), "без перемен экран больше не беспокоят");
}

#[test]
fn a_tap_resends_the_current_fact_even_when_it_equals_the_one_already_delivered() {
    let rig = SharingRig::new("link-tap");
    let mut link = ScreenSharingLink::new(rig.handle.clone());
    link.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    let first = link.poll();
    assert_eq!(
        statuses(&first).last(),
        Some(&SceneSharingStatus::Ready {
            address: address.to_string()
        })
    );

    // Экран нажал «выкл», потом «вкл»: он забыл адрес при каждом нажатии, а владелец успел вернуться к тому же факту.
    link.request(SceneSharingSwitch::Off);
    link.request(SceneSharingSwitch::On);
    let second_address = rig.wait_ready();
    let second = link.poll();

    assert_eq!(
        statuses(&second).last(),
        Some(&SceneSharingStatus::Ready {
            address: second_address.to_string()
        }),
        "после «выкл → вкл» экрану пришёл актуальный адрес, а не тишина"
    );
    assert!(
        !second
            .iter()
            .any(|action| matches!(action, ScreenAction::SceneSharingSwitchRestored(_))),
        "положение после нажатия экран знает сам"
    );
}

#[test]
fn the_last_fact_is_always_the_actual_one_after_a_burst_of_toggles() {
    let rig = SharingRig::new("link-burst");
    let mut link = ScreenSharingLink::new(rig.handle.clone());
    let mut received = Vec::new();
    for _ in 0..4 {
        link.request(SceneSharingSwitch::On);
        received.extend(statuses(&link.poll()));
        link.request(SceneSharingSwitch::Off);
        received.extend(statuses(&link.poll()));
    }
    link.request(SceneSharingSwitch::On);
    wait_for_status(&rig.handle, "Ready", |status| {
        matches!(status, SceneSharingStatus::Ready { .. })
    });
    received.extend(statuses(&link.poll()));

    let (_, actual) = rig.handle.status_snapshot();
    assert_eq!(
        received.last(),
        Some(&actual),
        "последним экран получил актуальный факт"
    );
}

#[test]
fn a_tap_makes_the_screen_hear_the_current_fact_again_even_when_the_owner_state_did_not_change() {
    let rig = SharingRig::new("link-retap");
    rig.handle.request(SceneSharingSwitch::On);
    let address = rig.wait_ready();
    let mut link = ScreenSharingLink::new(rig.handle.clone());
    link.poll();
    assert!(link.poll().is_empty(), "экран уже знает адрес");

    // Экран сам сбрасывает факт при нажатии на тумблер (включено поверх включённого владельца ничего не меняет),
    // поэтому связь обязана прислать текущий факт ещё раз, иначе тумблер завис бы на «запускается».
    link.request(SceneSharingSwitch::On);

    assert_eq!(
        statuses(&link.poll()),
        vec![SceneSharingStatus::Ready {
            address: address.to_string()
        }]
    );
}
