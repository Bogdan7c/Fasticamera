//! Замеры времени кадра и ожидание позднего захвата (сессия 07): вынесено из `session` без изменения поведения.

use std::time::Duration;

use shell_contract::clock::MonotonicNanos;
use shell_contract::time_source::{SystemTimeSource, TimeSource};
use shell_contract::turns;

use super::LOG_TARGET;
use crate::backend::{FrameLatchPlan, LatchWaitResult};
use crate::config::LateLatchMode;
use crate::thread::SleepUntilOutcome;

/// Ждёт момента позднего захвата перед опросом камеры, если это включено в плане и камера опрашивается на этом
/// тике (`camera_polled_on_tick`; тестовому паттерну и взведённому видеопути свежесть кадра на тике не нужна).
/// Только ожидание CPU, не GPU. `time` — часы порта, на чьей шкале задан `plan.latch_at`.
pub(super) fn wait_for_latch(
    plan: &FrameLatchPlan,
    camera_polled_on_tick: bool,
    time: &dyn TimeSource,
) -> LatchWaitResult {
    // Пошаговый режим (`sim-10`): часы стоят, кадр камеры подаёт водитель и ждёт ответа — ждать «свежее» нечего, а
    // предел сна по настоящим часам сделал бы итог зависимым от загрузки ПК.
    if plan.mode != LateLatchMode::BeforeCameraPoll || !camera_polled_on_tick || turns::driven_by_steps() {
        return LatchWaitResult::NotRequested;
    }
    match plan.wait_until_latch(time) {
        SleepUntilOutcome::Reached { .. } | SleepUntilOutcome::AlreadyPassed { .. } => LatchWaitResult::Waited,
        SleepUntilOutcome::RefusedTooFar { remaining } => {
            // Не warn на каждый кадр: при `Preferred` с далёкой линией это штатно, отказы
            // считает диагностика (`latch_waits_refused`).
            tracing::debug!(
                target: LOG_TARGET,
                remaining_us = remaining.as_micros(),
                max_wait_us = plan.max_wait.as_micros(),
                "момент позднего захвата дальше предела ожидания: камера опрошена сразу"
            );
            LatchWaitResult::RefusedBeyondBudget
        }
        // Часы порта стоят (пауза сцены): поток прождал предел и вернулся к командам. Итог тот же, что у отказа
        // по пределу, — камера опрошена без ожидания момента захвата.
        SleepUntilOutcome::Stalled { remaining } => {
            tracing::debug!(
                target: LOG_TARGET,
                remaining_us = remaining.as_micros(),
                "часы порта стоят: поздний захват прерван по пределу настоящего времени"
            );
            LatchWaitResult::RefusedBeyondBudget
        }
        SleepUntilOutcome::ClockFailed(error) => {
            tracing::warn!(target: LOG_TARGET, %error, "поздний захват без ожидания: часы не прочитались");
            LatchWaitResult::ClockFailed
        }
    }
}

/// «Сейчас» по настоящим монотонным часам ДЛЯ ЗАМЕРА длительности CPU кадра (не для решений: у них часы порта);
/// сбой чтения логируется и даёт `None` (замер пропускается).
pub(super) fn read_monotonic_clock() -> Option<MonotonicNanos> {
    SystemTimeSource
        .monotonic()
        .inspect_err(|error| tracing::warn!(target: LOG_TARGET, %error, "замер CPU кадра пропущен"))
        .ok()
}

/// Длительность между двумя замерами (ноль при обратном порядке); `None`, если замера нет.
pub(super) fn elapsed_between(earlier: Option<MonotonicNanos>, later: Option<MonotonicNanos>) -> Option<Duration> {
    let difference = later?.as_nanos().saturating_sub(earlier?.as_nanos());
    Some(Duration::from_nanos(u64::try_from(difference).unwrap_or(0)))
}
