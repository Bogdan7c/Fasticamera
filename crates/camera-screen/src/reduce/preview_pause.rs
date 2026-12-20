//! Пауза превью ради раздачи сцен в редьюсере (FR106): факт приложения о тумблере «Pause Preview» и охрана затвора.
//!
//! # Инварианты
//! * Решение «камера на паузе» принимает не этот файл, а `ScreenState::camera_activity_wish()` — одно место на все
//!   причины. Здесь только приём факта и отказ действиям, которые под такой паузой ничего не снимут.
//! * Охрана смотрит на ПОЖЕЛАНИЕ `PausedForSharing`, а не на «раздача включена и тумблер включён»: пока камера занята
//!   (идёт запись, отсчёт, снимок), пожелание — `Live`, и тап «стоп» или «отмена таймера» обязан работать.
//! * Охрана НЕ закрывает меню, режимы и страницу настроек: человеку нужен путь в настройки, чтобы выключить раздачу
//!   или тумблер (в отличие от `settings::require_page_closed`, где страница уже открыта).

use settings_contract::PausePreviewSwitch;

use super::Ctx;
use crate::action::ScreenAction;
use crate::outcome::{ActionOutcome, Rejection};

/// Действия, которые НАЧИНАЮТ съёмку или запись. Под паузой камеры они не сработают, поэтому получают явный отказ.
const fn starts_capture(action: &ScreenAction) -> bool {
    matches!(
        action,
        ScreenAction::ShutterTapped { .. } | ScreenAction::VolumeKey { .. } | ScreenAction::QuickTakeBegan { .. }
    )
}

/// Приложение сообщило действующее положение тумблера «Pause Preview» (закреп запуска поверх выбора человека).
pub(super) fn on_fact_changed(ctx: &mut Ctx<'_>, switch: PausePreviewSwitch) -> ActionOutcome {
    ctx.state.settings_view.accept_preview_pause_fact(switch);
    ActionOutcome::Applied
}

/// Охрана: пока камера на паузе ради раздачи, съёмка и запись отвергаются явным отказом (счётчик), а не молча.
pub(super) fn require_preview_running(ctx: &Ctx<'_>, action: &ScreenAction) -> Result<(), ActionOutcome> {
    if starts_capture(action) && ctx.state.is_preview_paused_for_sharing() {
        return Err(ActionOutcome::Rejected(Rejection::PreviewPausedForSharing));
    }
    Ok(())
}
