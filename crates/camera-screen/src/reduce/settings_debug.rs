//! Страница `Debug` в редьюсере: подтверждение очистки журналов «чёрного ящика» (FR19).
//!
//! # Инварианты
//! * Очистка необратима, поэтому нужны два касания строки подряд: первое взводит
//!   ([`ClearJournalsConfirmation::Armed`]), второе до конца срока шлёт `Effect::ClearFlightRecorderJournals`.
//!   Одно касание намерения не рождает.
//! * Взвод снимается: подтверждением, сроком (`Tick`), уходом со страницы, касанием другого пункта страницы.
//! * Что именно удалять (закрытые журналы, но не идущий) — решает владелец журнала в приложении; экран лишь просит.

use super::Ctx;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, Rejection};
use crate::settings_view::SettingsPage;
use shell_contract::clock::MonotonicNanos;
use shell_contract::haptics::HapticPattern;

/// Касание строки «Clear Journals»: первое взводит, второе подтверждает.
pub(super) fn on_clear_journals_tapped(ctx: &mut Ctx<'_>) -> ActionOutcome {
    // Строка существует только на странице `Debug`: касание вне неё — устаревшее действие страницы.
    if ctx.state.settings_view.route().current() != Some(SettingsPage::Debug) {
        return ActionOutcome::Rejected(Rejection::SettingsPageClosed);
    }
    if ctx.state.settings_view.clear_journals().is_armed() {
        ctx.state.settings_view.disarm_clear_journals();
        ctx.emit(Effect::ClearFlightRecorderJournals);
        ctx.emit(Effect::Haptic(HapticPattern::Warning));
    } else {
        let window_ms = ctx.config.settings_page.clear_journals_confirm_ms;
        let now = ctx.state.last_time;
        ctx.state.settings_view.arm_clear_journals(now, window_ms);
        ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
    }
    ActionOutcome::Applied
}

/// Время идёт: просроченное первое касание больше не ждёт подтверждения.
pub(super) fn expire_overdue_confirmation(ctx: &mut Ctx<'_>, now: MonotonicNanos) {
    ctx.state.settings_view.expire_clear_journals(now);
}

/// Касание другого пункта страницы отменяет начатую очистку.
pub(super) fn cancel_confirmation_on_other_row(ctx: &mut Ctx<'_>) {
    ctx.state.settings_view.disarm_clear_journals();
}
