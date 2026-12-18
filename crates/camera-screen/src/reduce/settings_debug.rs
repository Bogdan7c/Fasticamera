//! Страница `Debug` в редьюсере: подтверждение очистки журналов «чёрного ящика» (FR19) и RAW-сцен (`sim-04`).
//!
//! # Инварианты
//! * Очистка необратима, поэтому нужны два касания одной строки подряд: первое взводит её
//!   ([`ClearConfirmation::Armed`]), второе до конца срока шлёт намерение очистки этой строки
//!   (`Effect::ClearFlightRecorderJournals` или `Effect::ClearRawScenes`). Одно касание намерения не рождает.
//! * Ожидать подтверждения может только одна строка: касание второй строки очистки взводит её, а первую отпускает
//!   (иначе «Tap Again» повис бы на строке, которую человек уже не трогает).
//! * Взвод снимается: подтверждением, сроком (`Tick`), уходом со страницы, касанием другого пункта страницы.
//! * Что именно удалять (закрытые журналы и сцены, но не идущие) — решает владелец в приложении; экран лишь просит.

use super::Ctx;
use crate::effect::Effect;
use crate::outcome::{ActionOutcome, Rejection};
use crate::settings_view::{ClearTarget, SettingsPage};
use shell_contract::clock::MonotonicNanos;
use shell_contract::haptics::HapticPattern;

/// Касание строки очистки `target`: первое взводит, второе подтверждает.
pub(super) fn on_clear_tapped(ctx: &mut Ctx<'_>, target: ClearTarget) -> ActionOutcome {
    // Строки очистки существуют только на странице `Debug`: касание вне неё — устаревшее действие страницы.
    if ctx.state.settings_view.route().current() != Some(SettingsPage::Debug) {
        return ActionOutcome::Rejected(Rejection::SettingsPageClosed);
    }
    if ctx.state.settings_view.clear_confirmation().is_armed_for(target) {
        ctx.state.settings_view.disarm_clear();
        ctx.emit(clear_effect_of(target));
        ctx.emit(Effect::Haptic(HapticPattern::Warning));
    } else {
        let window_ms = ctx.config.settings_page.clear_journals_confirm_ms;
        let now = ctx.state.last_time;
        ctx.state.settings_view.arm_clear(target, now, window_ms);
        ctx.emit(Effect::Haptic(HapticPattern::SelectionTick));
    }
    ActionOutcome::Applied
}

/// Намерение приложению для подтверждённой очистки. Явный `match` без `_`: новая строка очистки без намерения
/// не соберётся.
const fn clear_effect_of(target: ClearTarget) -> Effect {
    match target {
        ClearTarget::Journals => Effect::ClearFlightRecorderJournals,
        ClearTarget::Scenes => Effect::ClearRawScenes,
    }
}

/// Время идёт: просроченное первое касание больше не ждёт подтверждения.
pub(super) fn expire_overdue_confirmation(ctx: &mut Ctx<'_>, now: MonotonicNanos) {
    ctx.state.settings_view.expire_clear(now);
}

/// Касание другого пункта страницы отменяет начатую очистку.
pub(super) fn cancel_confirmation_on_other_row(ctx: &mut Ctx<'_>) {
    ctx.state.settings_view.disarm_clear();
}
