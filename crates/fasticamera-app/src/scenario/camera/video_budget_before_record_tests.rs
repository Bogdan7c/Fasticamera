//! Тесты шага «действия до записи»: пока его нет в плане, шагов нет; пауза после действий держится по часам тика.

use super::super::video_budget::before_recording_steps;
use super::super::video_budget_actions::ActionRules;
use crate::video_budget_config::{BudgetAction, VideoBudgetPlan};

#[test]
fn a_plan_without_actions_before_recording_adds_no_step() {
    let steps = before_recording_steps(&VideoBudgetPlan::default(), ActionRules::default());
    assert!(steps.is_empty());
}

#[test]
fn a_plan_with_actions_before_recording_adds_one_step_with_a_longer_stage_timeout() {
    let plan = VideoBudgetPlan {
        actions_before_recording: vec![BudgetAction::Zoom],
        ..VideoBudgetPlan::default()
    };

    let steps = before_recording_steps(&plan, ActionRules::default());

    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].name(), super::STEP_NAME);
    // Пауза после действий законно длится дольше обычной стадии: срок стадии больше паузы.
    assert!(steps[0].stage_timeout() > plan.before_recording_settle());
}
