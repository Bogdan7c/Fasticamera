//! Сообщение об автоматическом переходе стабилизации на `Standard` после смены формата (решение 10.12.2026).
//!
//! Переход делает владелец настроек (`settings-contract`: `Horizon` в `4K` на `50/60 к/с` недоступен), экран только
//! СООБЩАЕТ о нём: сравнивает прежние живые значения с новым снимком и поднимает плашку тем же средством, что и
//! остальные сообщения видеорежима (`VideoAlert`). Плашка — информация, а не сбой: хаптики ошибки нет.
//!
//! # Инварианты
//! * Сообщение только за перевод, вызванный сменой формата: ручной выбор режима и неизменный режим плашки не дают.
//! * Пока открыта страница настроек, плашка не поднимается: перевод случился там (смена умолчания), а плашка
//!   рисуется на экране съёмки; человек, вернувшись, увидит уже новое значение.

use settings_contract::VideoSettings;

use super::Ctx;
use crate::look_view::ProblemKind;
use crate::video::VideoAlert;

/// Поднимает плашку, если между `previous` и текущим снимком режим стабилизации перешёл на ближайший доступный из-за
/// смены формата.
pub(super) fn announce_fallback_if_any(ctx: &mut Ctx<'_>, previous: &VideoSettings) {
    if ctx.state.is_settings_page_open() {
        return;
    }
    let current = ctx.state.settings_view.video();
    if current.stabilization_fallback_since(previous).is_some() {
        ctx.state
            .look
            .raise_local_problem(ProblemKind::Video(VideoAlert::HorizonUnavailableUsingStandard));
    }
}
