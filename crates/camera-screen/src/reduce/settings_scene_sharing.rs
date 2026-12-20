//! Тумблер «Share Scenes» на странице `Debug` в редьюсере (план `flight-recorder`, `sim-04b`).
//!
//! # Инварианты
//! * Нажатие меняет положение тумблера сразу (это выбор человека, экран не ждёт приложение) и даёт ровно один
//!   `Effect::SetSceneSharing` с НОВЫМ положением. Хаптики нет, как у остальных тумблеров настроек. Тумблер на
//!   другой странице не нажимается.
//! * Факт приложения ([`on_status_changed`]) положение не меняет и принимается при любой открытой странице (в том
//!   числе при закрытых настройках): служба живёт независимо от экрана.
//! * Состояние раздачи — не настройка: ни `Effect::Settings`, ни `RememberShooting` здесь не рождаются.
//! * Касание тумблера, как и касание любого другого пункта страницы, снимает взвод очистки («Tap Again to Clear»).

use super::Ctx;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::settings_view::{SceneSharingStatus, SceneSharingSwitch, SettingsPage, StatusVerdict};

/// Касание тумблера «Share Scenes».
pub(super) fn on_tapped(ctx: &mut Ctx<'_>) -> ActionOutcome {
    // Тумблер существует только на странице `Debug`: касание вне неё — устаревшее действие страницы.
    if ctx.state.settings_view.route().current() != Some(SettingsPage::Debug) {
        return ActionOutcome::Rejected(Rejection::SettingsPageClosed);
    }
    super::settings_debug::cancel_confirmation_on_other_row(ctx);
    let requested = ctx.state.settings_view.tap_scene_sharing();
    ctx.emit(Effect::SetSceneSharing(requested));
    ActionOutcome::Applied
}

/// Положение тумблера, которое сообщило приложение: закреп запуска или новый экран при живой раздаче. Эффекта нет:
/// приложение это положение уже знает, повторная просьба запустила бы службу второй раз. Принимается при любой странице.
pub(super) fn on_switch_restored(ctx: &mut Ctx<'_>, switch: SceneSharingSwitch) -> ActionOutcome {
    if ctx.state.settings_view.restore_scene_sharing_switch(switch) {
        ActionOutcome::Applied
    } else {
        ActionOutcome::NoChange(NoChangeReason::ValueUnchanged)
    }
}

/// Факт приложения о службе раздачи.
pub(super) fn on_status_changed(ctx: &mut Ctx<'_>, status: SceneSharingStatus) -> ActionOutcome {
    match ctx.state.settings_view.accept_scene_sharing_status(status) {
        StatusVerdict::Applied => ActionOutcome::Applied,
        StatusVerdict::Unchanged => ActionOutcome::NoChange(NoChangeReason::ValueUnchanged),
        StatusVerdict::IgnoredWhileSwitchOff => ActionOutcome::NoChange(NoChangeReason::StaleSceneSharingFact),
    }
}
