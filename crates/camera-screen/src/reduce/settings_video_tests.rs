//! Тесты отпускания постоянных прав SAF на живом редьюсере: каталог, переставший быть местом записи, и каталог,
//! выбранный в пикере, но не принятый экраном, отдают платформе просьбу `Effect::ReleaseSafGrant`; рабочее место
//! записи не отпускается никогда.

use shell_contract::saf_storage::{SafPickOutcome, SafPickRequestId, SafPickResult, SafRejectionCause};
use video_contract::{StorageDestination, UriRef};

use crate::action::ScreenAction;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, NoChangeReason};
use crate::settings_page::{SafNotice, SafPickerTarget};
use crate::settings_view::SettingsPage;
use crate::test_support::{Screen, settings_facts};

const TREE_X: &str = "content://tree/x";
const TREE_Y: &str = "content://tree/y";

fn uri(text: &str) -> UriRef {
    UriRef::try_from(text.to_owned()).expect("адрес годится")
}

fn release_of(tree: &str) -> Effect {
    Effect::ReleaseSafGrant {
        tree_uri: tree.to_owned(),
    }
}

/// Все просьбы отпустить право среди эффектов (по порядку).
fn releases(effects: &[Effect]) -> Vec<&Effect> {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::ReleaseSafGrant { .. }))
        .collect()
}

/// Экран, которому приложение прислало снимок с местом записи `destination`.
fn screen_with_storage(destination: StorageDestination) -> Screen {
    let mut screen = Screen::ready();
    screen.step(settings_facts(|settings| settings.video.storage = destination));
    screen
}

fn change_storage(screen: &mut Screen, destination: StorageDestination) -> Vec<Effect> {
    screen
        .step(settings_facts(|settings| settings.video.storage = destination))
        .effects
}

/// Страница выбора места записи и открытый пикер: возвращает номер, на который платформа ответит.
fn open_picker(screen: &mut Screen, target: SafPickerTarget, id: u64) -> SafPickRequestId {
    screen.step(ScreenAction::ControlsMenuOpenRequested);
    screen.step(ScreenAction::ControlsItemSelected(crate::tools::ToolId::Settings));
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::Video));
    screen.step(ScreenAction::SettingsPagePushed(SettingsPage::VideoStorageDestination));
    screen.step(ScreenAction::SafPickerRequested(target));
    let id = SafPickRequestId(id);
    screen.step(ScreenAction::SafDirectoryRequestIssued { id, target });
    id
}

fn selected(id: SafPickRequestId, tree: &str, is_removable_usb: bool) -> ScreenAction {
    ScreenAction::SafDirectoryPicked(SafPickResult {
        id,
        outcome: SafPickOutcome::Selected {
            tree_uri: tree.to_owned(),
            label: "Drive".to_owned(),
            is_removable_usb,
        },
    })
}

#[test]
fn the_first_snapshot_releases_nothing_and_leaving_the_tree_for_dcim_releases_it() {
    let mut screen = Screen::ready();
    let first = screen.step(settings_facts(|s| {
        s.video.storage = StorageDestination::CustomSafFolder(uri(TREE_X))
    }));
    assert!(
        releases(&first.effects).is_empty(),
        "на первом снимке прежнего места нет"
    );

    let effects = change_storage(&mut screen, StorageDestination::DefaultMediaStore);
    assert_eq!(releases(&effects), [&release_of(TREE_X)]);
}

#[test]
fn replacing_a_tree_with_another_releases_the_old_one_only() {
    let mut screen = screen_with_storage(StorageDestination::UsbOtgSaf(uri(TREE_X)));
    let effects = change_storage(&mut screen, StorageDestination::CustomSafFolder(uri(TREE_Y)));
    assert_eq!(releases(&effects), [&release_of(TREE_X)]);
}

#[test]
fn an_unchanged_or_same_tree_snapshot_releases_nothing() {
    let mut screen = screen_with_storage(StorageDestination::CustomSafFolder(uri(TREE_X)));
    let repeated = change_storage(&mut screen, StorageDestination::CustomSafFolder(uri(TREE_X)));
    assert!(releases(&repeated).is_empty());
    let other_kind = change_storage(&mut screen, StorageDestination::UsbOtgSaf(uri(TREE_X)));
    assert!(
        releases(&other_kind).is_empty(),
        "тот же каталог под другим видом ещё нужен"
    );
}

#[test]
fn a_non_removable_tree_picked_for_usb_is_refused_and_its_grant_released() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);
    let id = open_picker(&mut screen, SafPickerTarget::UsbOtg, 3);

    let transition = screen.step(selected(id, TREE_Y, false));

    assert_eq!(releases(&transition.effects), [&release_of(TREE_Y)]);
    assert_eq!(
        screen.state.settings_view().saf_notice(),
        Some(SafNotice::UsbDriveNotRemovable)
    );
    assert!(
        !transition.effects.iter().any(|e| matches!(e, Effect::Settings(_))),
        "место записи не менялось"
    );
}

#[test]
fn a_refused_pick_of_the_working_folder_does_not_release_its_grant() {
    let mut screen = screen_with_storage(StorageDestination::UsbOtgSaf(uri(TREE_X)));
    let id = open_picker(&mut screen, SafPickerTarget::UsbOtg, 3);

    let transition = screen.step(selected(id, TREE_X, false));

    assert!(
        releases(&transition.effects).is_empty(),
        "рабочее право не должно умереть вместе с отказом"
    );
    assert_eq!(
        screen.state.settings_view().saf_notice(),
        Some(SafNotice::UsbDriveNotRemovable)
    );
}

#[test]
fn an_unparsable_tree_address_is_released_by_its_raw_string() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);
    let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 4);

    let transition = screen.step(selected(id, "content://tree/\u{7}bad", false));

    assert_eq!(releases(&transition.effects), [&release_of("content://tree/\u{7}bad")]);
    assert_eq!(
        screen.state.settings_view().saf_notice(),
        Some(SafNotice::FolderUnavailable)
    );
}

#[test]
fn a_blank_tree_address_has_nothing_to_release() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);
    let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 4);

    let transition = screen.step(selected(id, "   ", false));

    assert!(releases(&transition.effects).is_empty());
    assert_eq!(
        screen.state.settings_view().saf_notice(),
        Some(SafNotice::FolderUnavailable)
    );
}

#[test]
fn an_adopted_tree_is_kept_and_becomes_the_destination() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);
    let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 5);

    let transition = screen.step(selected(id, TREE_Y, false));

    assert!(releases(&transition.effects).is_empty());
    assert!(transition.effects.contains(&Effect::Settings(
        settings_contract::SettingChange::VideoStorageDestination(StorageDestination::CustomSafFolder(uri(TREE_Y)))
    )));
}

#[test]
fn results_without_a_tree_never_release_anything() {
    for outcome in [
        SafPickOutcome::Cancelled,
        SafPickOutcome::Unavailable,
        SafPickOutcome::Rejected {
            cause: SafRejectionCause::NotWritable,
        },
    ] {
        let mut screen = screen_with_storage(StorageDestination::CustomSafFolder(uri(TREE_X)));
        let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 6);
        let transition = screen.step(ScreenAction::SafDirectoryPicked(SafPickResult {
            id,
            outcome: outcome.clone(),
        }));
        assert!(releases(&transition.effects).is_empty(), "{outcome:?}");
    }
}

#[test]
fn a_selected_result_nobody_waits_for_releases_its_grant() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);

    // Пикер не открывали вовсе (поток `Idle`).
    let idle = screen.step(selected(SafPickRequestId(9), TREE_Y, false));
    assert_eq!(releases(&idle.effects), [&release_of(TREE_Y)]);
    assert_eq!(idle.outcome, ActionOutcome::Applied);

    // Пикер ждёт номер 3, а пришёл номер 8.
    let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 3);
    let mismatched = screen.step(selected(SafPickRequestId(id.0 + 5), TREE_Y, false));
    assert_eq!(releases(&mismatched.effects), [&release_of(TREE_Y)]);
}

#[test]
fn a_stale_selected_result_for_the_working_folder_keeps_its_grant() {
    let mut screen = screen_with_storage(StorageDestination::CustomSafFolder(uri(TREE_X)));

    let stale = screen.step(selected(SafPickRequestId(9), TREE_X, false));

    assert!(releases(&stale.effects).is_empty());
    assert_eq!(stale.outcome, ActionOutcome::NoChange(NoChangeReason::StaleTextResult));
}

#[test]
fn a_stale_result_without_a_tree_changes_nothing() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);
    let stale = screen.step(ScreenAction::SafDirectoryPicked(SafPickResult {
        id: SafPickRequestId(9),
        outcome: SafPickOutcome::Cancelled,
    }));
    assert!(stale.effects.is_empty());
    assert_eq!(stale.outcome, ActionOutcome::NoChange(NoChangeReason::StaleTextResult));
}

/// Отказ владельца настроек по месту записи (причина для проверки неважна: экран смотрит на пункт).
fn storage_rejected() -> ScreenAction {
    ScreenAction::SettingRejected(settings_contract::SettingRejected {
        item: settings_contract::SettingItem::VideoStorageDestination,
        reason: settings_contract::RejectionReason::TimerSlotsNotIncreasing,
    })
}

#[test]
fn a_tree_the_settings_owner_rejects_after_a_good_pick_has_its_grant_released() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);
    let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 7);
    screen.step(selected(id, TREE_Y, false));

    let rejection = screen.step(storage_rejected());

    assert_eq!(releases(&rejection.effects), [&release_of(TREE_Y)]);
    // Второй отказ того же предложения право повторно не отпускает.
    assert!(releases(&screen.step(storage_rejected()).effects).is_empty());
}

#[test]
fn a_tree_the_owner_adopted_is_not_released_by_a_later_rejection_of_something_else_in_storage() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);
    let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 7);
    screen.step(selected(id, TREE_Y, false));
    change_storage(&mut screen, StorageDestination::CustomSafFolder(uri(TREE_Y)));

    let rejection = screen.step(storage_rejected());

    assert!(releases(&rejection.effects).is_empty(), "каталог принят и работает");
}

#[test]
fn a_rejection_after_re_picking_the_working_folder_keeps_the_working_grant() {
    let mut screen = screen_with_storage(StorageDestination::CustomSafFolder(uri(TREE_X)));
    let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 7);
    screen.step(selected(id, TREE_X, false));

    let rejection = screen.step(storage_rejected());

    assert!(
        releases(&rejection.effects).is_empty(),
        "рабочее место записи не отпускается никогда"
    );
}

#[test]
fn a_rejection_of_another_item_releases_nothing_and_keeps_the_proposal_waiting() {
    let mut screen = screen_with_storage(StorageDestination::DefaultMediaStore);
    let id = open_picker(&mut screen, SafPickerTarget::CustomFolder, 7);
    screen.step(selected(id, TREE_Y, false));

    let other = screen.step(ScreenAction::SettingRejected(settings_contract::SettingRejected {
        item: settings_contract::SettingItem::TimerSlots,
        reason: settings_contract::RejectionReason::TimerSlotsNotIncreasing,
    }));
    assert!(releases(&other.effects).is_empty());

    let storage = screen.step(storage_rejected());
    assert_eq!(releases(&storage.effects), [&release_of(TREE_Y)]);
}
