//! Вердикт сценария `video-budget` по готовому отчёту: что считается нарушением в каком режиме приёмки.
//!
//! Две категории:
//! * ЖЁСТКИЕ ошибки (в обоих режимах): шаг провален (путь не взведён, запись не началась или оборвалась, файл не
//!   сохранён), не записано ни одного ролика, кодер потерян (`encoders_lost` вырос) — запись, которой нет, мерить
//!   нечем;
//! * ПРИЁМКА (`enforce`): потерян хотя бы один кадр, любой сбой записи, верхняя оценка GPU выше бюджета, GPU шага не
//!   замерен, подавление не подтверждено статусом рендера. В `measure_only` то же попадает в отчёт числами и
//!   `warnings`, но прогон не проваливает.

use super::video_budget_report::VideoBudgetReport;
use crate::video_budget_config::BudgetAcceptance;

/// Нарушения отчёта. `early_error` — причина раннего завершения от исполнителя шагов.
pub fn violations_of(report: &VideoBudgetReport, early_error: Option<&str>) -> Vec<String> {
    let mut violations = Vec::new();
    if let Some(error) = early_error {
        violations.push(error.to_owned());
    }
    for step in report.steps.iter().filter(|step| !step.passed) {
        violations.push(format!("шаг {} не пройден: {}", step.name, step.detail));
    }
    if report.clip.is_none() {
        violations.push("ролик не записан: файл не сохранён".to_owned());
    }
    if let Some(clip) = report.clip.as_ref()
        && report.recorded_uris != [clip.uri.clone()]
    {
        violations.push(format!(
            "журнал записи {:?} не совпадает с единственным роликом шага {:?}: за прогон должен появиться ровно один видеофайл",
            report.recorded_uris, clip.uri
        ));
    }
    let Some(losses) = report.losses.as_ref() else {
        violations.push("измерение не завершено: нет итога записи".to_owned());
        return violations;
    };
    if losses.counters.encoders_lost > 0 {
        violations.push(format!(
            "кодер потерян во время записи ({} раз): {:?}",
            losses.counters.encoders_lost, losses.last_encoder_loss
        ));
    }
    if report.plan.acceptance == BudgetAcceptance::Enforce {
        if losses.frames_lost > 0 {
            violations.push(format!("потеряно кадров за запись: {}", losses.frames_lost));
        }
        if losses.faults > 0 {
            violations.push(format!("сбоев записи без числа кадров: {}", losses.faults));
        }
        if let Some(applied) = report.applied.as_ref()
            && !applied.suppression_confirmed
        {
            violations.push("подавление работ GPU не подтверждено статусом рендера".to_owned());
        }
        match report.budget.as_ref() {
            Some(budget) => match (budget.over_budget, budget.gpu_per_frame_p95_upper_bound_ms) {
                (Some(true), Some(bound)) => violations.push(format!(
                    "GPU на кадр (сумма p95) {bound:.2} мс выше бюджета {:.2} мс ({:.0} % периода {:.2} мс)",
                    budget.budget_ms,
                    budget.fraction * 100.0,
                    budget.frame_period_ms
                )),
                (None, _) | (_, None) => violations.push("GPU шага видео не замерен: бюджет не проверен".to_owned()),
                (Some(false), Some(_)) => {}
            },
            None => violations.push("бюджет не вычислен: нет ролика или сводок окна".to_owned()),
        }
    }
    violations
}

#[cfg(test)]
#[path = "video_budget_verdict_tests.rs"]
mod tests;
