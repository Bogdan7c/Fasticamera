//! Компенсация экспозиции: «солнце», ползунок панели, сброс, программная установка.
//!
//! Камере уходит `SetExposureBias` по действиям пользователя и когда значение изменилось программно
//! (восстановление памяти съёмки, новый шаг EV): это решение экрана, он единственный владелец значения.

use camera_contract::control::ExposureBias;
use shell_contract::clock::MonotonicNanos;

use super::Ctx;
use crate::effect::{Effect, ScreenCameraIntent};
use crate::exposure::ExposureChange;
use crate::facts::CameraPresence;
use crate::outcome::{ActionOutcome, NoChangeReason, Rejection};
use crate::state::PanelState;

/// Перетаскивание: значение квантуется к шагу 1/3 EV и пределам.
pub(super) fn on_drag(ctx: &mut Ctx<'_>, requested: ExposureBias, at: MonotonicNanos) -> ActionOutcome {
    if let Some(rejection) = check_adjustable(ctx) {
        return ActionOutcome::Rejected(rejection);
    }
    // Пока палец двигает «солнце», квадрат фокуса не должен гаснуть — в том числе когда шаг не сменился
    // (движение внутри шага 1/3 EV, упор в предел): срок продлевается до проверки на «значение то же».
    ctx.state.focus.keep_alive(at);
    let config = ctx.state.exposure_config();
    let steps = ctx.state.exposure.quantize(requested, &config);
    if ctx.state.exposure.set_by_user(steps) == ExposureChange::Unchanged {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    send_current_bias(ctx);
    ActionOutcome::Applied
}

/// Палец держит «солнце» (событие пана без обязательной смены шага): продлевает жизнь индикатора фокуса.
///
/// Только срок индикатора: значение EV не трогается и камере ничего не уходит (никакого эха). Если
/// индикатор уже скрыт, действие ничего не оживляет — скрытый индикатор возвращает только новый тап.
pub(super) fn on_sun_held(ctx: &mut Ctx<'_>, at: MonotonicNanos) -> ActionOutcome {
    if ctx.state.facts.manual_exposure.is_fully_manual() {
        return ActionOutcome::Rejected(Rejection::ExposureUnsupported);
    }
    ctx.state.focus.keep_alive(at);
    ActionOutcome::Applied
}

/// Кнопка сброса панели: значение 0.
pub(super) fn on_reset(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if let Some(rejection) = check_adjustable(ctx) {
        return ActionOutcome::Rejected(rejection);
    }
    if ctx.state.exposure.set_by_user(0) == ExposureChange::Unchanged {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    send_current_bias(ctx);
    ActionOutcome::Applied
}

/// Синхронизация шкалы с действующим значением камеры: значение меняется, камере ничего не уходит.
/// Кнопка «×» панели экспозиции.
pub(super) fn on_panel_close(ctx: &mut Ctx<'_>) -> ActionOutcome {
    if ctx.state.panel != PanelState::ExposurePanel {
        return ActionOutcome::NoChange(NoChangeReason::ValueUnchanged);
    }
    ctx.state.panel = PanelState::Closed;
    ActionOutcome::Applied
}

/// Отправляет камере текущее значение (используют и обработчик фактов, когда диапазон сузился).
/// Значение EV изменилось не жестом (восстановление, пересчёт под новый шаг): живой камере оно уходит сразу, не
/// живой — откладывается до момента, когда она станет живой (`take_deferred_bias_send`), чтобы экран и камера не
/// разошлись.
pub(super) fn send_or_defer_bias(ctx: &mut Ctx<'_>) {
    if super::settings::camera_is_live(ctx) {
        send_current_bias(ctx);
    } else {
        ctx.state.exposure.defer_send_until_camera_live();
    }
}

pub(super) fn send_current_bias(ctx: &mut Ctx<'_>) {
    let bias = ctx.state.exposure.bias(&ctx.state.exposure_config());
    ctx.emit(Effect::Camera(ScreenCameraIntent::SetExposureBias(bias)));
}

fn check_adjustable(ctx: &Ctx<'_>) -> Option<Rejection> {
    if ctx.state.facts.presence != CameraPresence::Live {
        return Some(Rejection::CameraNotLive);
    }
    if ctx.state.facts.manual_exposure.is_fully_manual() {
        return Some(Rejection::ExposureUnsupported);
    }
    if !ctx.state.exposure.limits().is_adjustable() {
        return Some(Rejection::ExposureUnsupported);
    }
    None
}
