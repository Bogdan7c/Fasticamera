//! Вердикт сценария `video-budget` в режиме RAW-сцены: что считается нарушением в каком режиме приёмки.
//!
//! Две категории:
//! * ЖЁСТКИЕ ошибки (в обоих режимах): шаг провален, новой папки сцены нет или их несколько, сцена не закрыта или не
//!   читается — снятой сцены, которую можно разобрать, нет, и мерить нечем;
//! * ПРИЁМКА (`enforce`): сцена кончилась НЕ по плану (не стоп и не предел объёма), рекордер потерял кадры посреди
//!   потока (в целой сцене их не бывает), разгон не кончился (в сцене нет полезной части), читатель формата отбросил
//!   часть записи. В `measure_only` то же попадает в отчёт числами, но прогон не проваливает.
//!
//! Что НЕ нарушение ни в одном режиме, а факт: потери камеры (их не видел и телефон), кадры, брошенные при смене
//! потока (часть смены объектива), кадры без полного ответа камеры, паузы.

use super::raw_scene_report::RawSceneReport;
use crate::video_budget_config::BudgetAcceptance;

/// Нарушения отчёта. `early_error` — причина раннего завершения от исполнителя шагов.
pub fn violations_of(report: &RawSceneReport, early_error: Option<&str>) -> Vec<String> {
    let mut violations = Vec::new();
    if let Some(error) = early_error {
        violations.push(error.to_owned());
    }
    for step in report.steps.iter().filter(|step| !step.passed) {
        violations.push(format!("шаг {} не пройден: {}", step.name, step.detail));
    }
    let Some(findings) = report.findings.as_ref() else {
        violations.push(format!(
            "сцена не закрыта или не найдена: {}",
            report
                .scene
                .not_closed_reason
                .as_deref()
                .unwrap_or("причина не названа")
        ));
        return violations;
    };
    if report.plan.acceptance == BudgetAcceptance::Enforce {
        if !findings.ending.kind.is_planned() {
            violations.push(format!(
                "сцена кончилась не по плану: {:?}{}",
                findings.ending.kind,
                findings
                    .ending
                    .detail
                    .as_deref()
                    .map(|detail| format!(" ({detail})"))
                    .unwrap_or_default()
            ));
        }
        if findings.losses.recorder_lost_frames > 0 {
            violations.push(format!(
                "рекордер потерял кадров посреди потока: {} (в целой сцене их не бывает)",
                findings.losses.recorder_lost_frames
            ));
        }
        if !findings.warm_up.reached {
            violations.push(
                "разгон не кончился до конца сцены: полезной части нет (запись короче разгона или кадров не хватило)"
                    .to_owned(),
            );
        }
        if !findings.reader_warnings.is_empty() {
            violations.push(format!(
                "читатель формата отбросил часть записи: {}",
                findings.reader_warnings.join("; ")
            ));
        }
        // Входы для порта (sim-05): сцена без них порту не нужна. Проверка видит и «журнал выключен»: в приёмке это
        // нарушение, в `measure_only` — только числа в отчёте.
        if let Some(error) = report.inputs_error.as_deref() {
            violations.push(format!("входы сцены: {error}"));
        }
        if let Some(inputs) = report.inputs.as_ref() {
            violations.extend(inputs.problems.iter().map(|problem| format!("входы сцены: {problem}")));
        }
    }
    violations
}
