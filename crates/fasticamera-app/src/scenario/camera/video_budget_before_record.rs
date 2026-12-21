//! Шаг «действия до записи» сценария `video-budget` (`actions_before_recording`, sim-05): действия плана выполняются и
//! подтверждаются ДО нажатия `Record`, затем держится пауза не короче предыстории журнала.
//!
//! # Зачем
//! Журнал начинается с двухсекундной предыстории, поэтому состояние, выставленное задолго до старта (зум, объектив,
//! точка замера, поправка EV, ручные значения, белое), в файл попадает только как «состояние в силе в начале файла»
//! (`cause: journal_file_start`, E136). Свежее действие предыстории его бы подменило. Пауза после последнего действия
//! ([`crate::video_budget_config::VideoBudgetPlan::before_recording_settle_ms`], умолчание 3 с) гарантирует, что
//! действия остались ЗА предысторией.
//!
//! # Как
//! Те же исполнители действий, что у записи ([`ActionRun`]), только рекордер обязан простаивать. Шаг не объявляет себя
//! пройденным сам: каждое действие ждёт наблюдаемого результата, а пауза отсчитывается по часам тика.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::video_budget_actions::{ActionPoll, ActionRules, ActionRun};
use super::video_ui_smoke_obs::TickObs;
use super::video_ui_smoke_steps::{Cmds, Poll, STAGE_TIMEOUT, SmokeStep};
use crate::video_budget_config::BudgetAction;

/// Имя шага в отчёте.
pub const STEP_NAME: &str = "before_recording_actions";

/// Стадия шага.
#[derive(Debug)]
enum Stage {
    /// Идут действия по очереди.
    Actions,
    /// Все действия подтверждены; пауза держится с этого момента.
    Settling { since: Instant },
}

/// Шаг: действия до записи и пауза после них.
pub struct BeforeRecordingActions {
    pending: VecDeque<BudgetAction>,
    running: Option<ActionRun>,
    rules: ActionRules,
    settle: Duration,
    stage: Stage,
    /// Что подтвердили действия (идёт в текст итога шага).
    confirmed: Vec<String>,
}

impl BeforeRecordingActions {
    /// Шаг по действиям плана; `settle` — пауза после последнего действия.
    pub fn new(actions: &[BudgetAction], rules: ActionRules, settle: Duration) -> Self {
        Self {
            pending: actions.iter().copied().collect(),
            running: None,
            rules,
            settle,
            stage: Stage::Actions,
            confirmed: Vec::new(),
        }
    }
}

impl SmokeStep for BeforeRecordingActions {
    fn name(&self) -> &'static str {
        STEP_NAME
    }

    fn stage(&self) -> String {
        match (&self.stage, &self.running) {
            (Stage::Settling { .. }, _) => "Settling".to_owned(),
            (Stage::Actions, Some(run)) => run.stage_name(),
            (Stage::Actions, None) => "NextAction".to_owned(),
        }
    }

    /// Стадия паузы законно длится дольше обычной: срок — пауза плюс обычный запас.
    fn stage_timeout(&self) -> Duration {
        STAGE_TIMEOUT + self.settle
    }

    fn poll(&mut self, obs: &TickObs, cmds: &mut Cmds) -> Poll {
        match self.stage {
            Stage::Actions => {
                if self.running.is_none() {
                    match self.pending.pop_front() {
                        Some(action) => self.running = Some(ActionRun::before_recording(action, self.rules)),
                        None => {
                            self.stage = Stage::Settling { since: obs.now };
                            return Poll::Wait;
                        }
                    }
                }
                let Some(run) = self.running.as_mut() else {
                    return Poll::Wait;
                };
                match run.poll(obs, cmds) {
                    ActionPoll::Running => Poll::Wait,
                    ActionPoll::Done(detail) => {
                        self.confirmed.push(format!("{:?}: {detail}", run.action()));
                        self.running = None;
                        Poll::Wait
                    }
                    ActionPoll::Fail(reason) => Poll::Fail(format!("действие до записи не подтверждено: {reason}")),
                }
            }
            Stage::Settling { since } => {
                if obs.now.saturating_duration_since(since) >= self.settle {
                    Poll::Done(format!(
                        "{} действий до записи подтверждены, пауза {} мс держалась: {}",
                        self.confirmed.len(),
                        self.settle.as_millis(),
                        self.confirmed.join("; ")
                    ))
                } else {
                    Poll::Wait
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "video_budget_before_record_tests.rs"]
mod tests;
