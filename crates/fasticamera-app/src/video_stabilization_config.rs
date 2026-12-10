//! Секция `camera.video_stabilization` конфига нативной части: бюджеты задержки видеостабилизатора.
//!
//! Бюджет — на сколько кадр показывается и пишется позже ради симметричного окна сглаживания
//! (`video_stabilization::StabilizationLatencyBudgets`): больше бюджет — сильнее гасится качка от шага,
//! заметнее отстаёт видоискатель. Итоговые значения владелец выбирает на телефоне сравнением A/B, поэтому
//! они задаются параметрами запуска без пересборки:
//!
//! | параметр запуска | поле JSON | режимы |
//! |---|---|---|
//! | `stab_budget_standard_ms` | `camera.video_stabilization.latency_budgets.standard_ms` | `Standard` |
//! | `stab_budget_action_ms` | `camera.video_stabilization.latency_budgets.action_and_horizon_ms` | `Action`, `Horizon` |
//!
//! Без параметра действует умолчание владельца числа (`≈ 67` и `≈ 133 мс`). Здесь только разбор и проверка:
//! пределы (`≈ 17…200 мс`) принадлежат `video-stabilization`, значение вне пределов отвергает запуск с именем
//! поля, а не подменяется молча.

use std::time::Duration;

use serde::Deserialize;
use video_stabilization::{
    LatencyBudgetError, LatencyBudgetSlot, MAX_LOOK_AHEAD_BUDGET, MIN_LOOK_AHEAD_BUDGET, StabilizationLatencyBudgets,
    StabilizationLatencyBudgetsSpec,
};

/// Имя поля бюджета режима `Standard` (для сообщений об ошибках).
const STANDARD_FIELD: &str = "camera.video_stabilization.latency_budgets.standard_ms";
/// Имя поля общего бюджета режимов `Action` и `Horizon`.
const ACTION_AND_HORIZON_FIELD: &str = "camera.video_stabilization.latency_budgets.action_and_horizon_ms";

/// Миллисекунд в секунде (бюджеты в конфиге — в миллисекундах, в стабилизаторе — `Duration`).
const MILLIS_PER_SECOND: f64 = 1_000.0;

/// Секция `camera.video_stabilization`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoStabilizationConfig {
    /// Бюджеты задержки `look-ahead` по режимам.
    pub latency_budgets: LatencyBudgetsConfig,
}

/// Бюджеты задержки в миллисекундах, как их прислал запуск. `None` — параметра нет, действует умолчание.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LatencyBudgetsConfig {
    /// Бюджет режима `Standard`, мс.
    pub standard_ms: Option<f64>,
    /// Общий бюджет режимов `Action` и `Horizon`, мс.
    pub action_and_horizon_ms: Option<f64>,
}

/// Почему секция `camera.video_stabilization` неверна.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum VideoStabilizationConfigError {
    /// Бюджет не число (`NaN`, бесконечность) или вне пределов стабилизатора.
    #[error("{field} = {value_ms}: нужно от {min_ms:.1} до {max_ms:.1} мс")]
    LatencyBudgetOutOfRange {
        /// Полное имя поля в JSON.
        field: &'static str,
        /// Присланное значение, мс.
        value_ms: f64,
        /// Наименьший допустимый бюджет, мс.
        min_ms: f64,
        /// Наибольший допустимый бюджет, мс.
        max_ms: f64,
    },
}

impl VideoStabilizationConfig {
    /// Проверяет секцию (те же правила, что у [`Self::latency_budgets`]).
    pub fn validate(&self) -> Result<(), VideoStabilizationConfigError> {
        self.latency_budgets().map(|_| ())
    }

    /// Проверенные бюджеты задержки: присланные значения поверх умолчаний стабилизатора.
    pub fn latency_budgets(&self) -> Result<StabilizationLatencyBudgets, VideoStabilizationConfigError> {
        let defaults = StabilizationLatencyBudgets::DEFAULT;
        let standard_ms = self.latency_budgets.standard_ms;
        let action_and_horizon_ms = self.latency_budgets.action_and_horizon_ms;
        let spec = StabilizationLatencyBudgetsSpec {
            standard: budget_or_default(STANDARD_FIELD, standard_ms, defaults.standard())?,
            action_and_horizon: budget_or_default(
                ACTION_AND_HORIZON_FIELD,
                action_and_horizon_ms,
                defaults.action_and_horizon(),
            )?,
        };
        StabilizationLatencyBudgets::new(spec).map_err(|error| match error {
            LatencyBudgetError::OutOfRange { slot, budget } => out_of_range(field_of(slot), millis_of(budget)),
        })
    }
}

/// Имя поля конфига для бюджета стабилизатора.
const fn field_of(slot: LatencyBudgetSlot) -> &'static str {
    match slot {
        LatencyBudgetSlot::Standard => STANDARD_FIELD,
        LatencyBudgetSlot::ActionAndHorizon => ACTION_AND_HORIZON_FIELD,
    }
}

/// Переводит присланные миллисекунды в `Duration`; без значения — умолчание.
///
/// Не-число и отрицательное значение отвергаются здесь (у `Duration` их нет), пределы — ниже, в
/// `StabilizationLatencyBudgets::new`.
fn budget_or_default(
    field: &'static str,
    value_ms: Option<f64>,
    default: Duration,
) -> Result<Duration, VideoStabilizationConfigError> {
    let Some(value_ms) = value_ms else {
        return Ok(default);
    };
    // Верхний предел проверяется и здесь: `Duration::from_secs_f64` паникует на слишком больших числах.
    if !value_ms.is_finite() || value_ms < 0.0 || value_ms > millis_of(MAX_LOOK_AHEAD_BUDGET) {
        return Err(out_of_range(field, value_ms));
    }
    Ok(Duration::from_secs_f64(value_ms / MILLIS_PER_SECOND))
}

fn out_of_range(field: &'static str, value_ms: f64) -> VideoStabilizationConfigError {
    VideoStabilizationConfigError::LatencyBudgetOutOfRange {
        field,
        value_ms,
        min_ms: millis_of(MIN_LOOK_AHEAD_BUDGET),
        max_ms: millis_of(MAX_LOOK_AHEAD_BUDGET),
    }
}

fn millis_of(duration: Duration) -> f64 {
    duration.as_secs_f64() * MILLIS_PER_SECOND
}

#[cfg(test)]
#[path = "video_stabilization_config_tests.rs"]
mod tests;
