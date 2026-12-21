//! Проверка входов сцены на телефоне: после закрытия сцены читает её тем же читателем, что и порт, и называет, чего
//! порту не хватает (sim-05, FR108).
//!
//! Разбор живёт в [`crate::input_journal::scene_check`] (его же гоняют тесты конвейера ПК-стенда); здесь только перевод
//! плана прогона в ожидания и ограничение текста, чтобы строка результата не вышла за предел 32 КиБ.

use std::path::Path;

use scene_inputs::SceneInputs;

use super::raw_scene_inputs_plan::InputsExpectations;
use super::video_budget_report::clip_text;
use crate::input_journal::scene_check::{SceneInputsFindings, check_scene_inputs};

/// Сколько нарушений остаётся в отчёте поимённо; остальное — одной строкой со счётом.
const MAX_REPORTED_PROBLEMS: usize = 12;

/// Проверка входов сцены `directory` по плану прогона. Сцену, которую нельзя открыть, проверка не выдумывает:
/// её отсутствие называет `raw_scene_findings`.
pub fn read_scene_inputs(directory: &Path, expectations: &InputsExpectations) -> Result<SceneInputsFindings, String> {
    let scene =
        SceneInputs::open(directory).map_err(|error| format!("сцена не открылась читателем входов: {error}"))?;
    Ok(bounded(check_scene_inputs(
        &scene,
        &expectations.to_scene_expectations(),
    )))
}

/// Текст нарушений ограничен: он идёт в отчёт, строку результата и вердикт.
fn bounded(mut findings: SceneInputsFindings) -> SceneInputsFindings {
    let total = findings.problems.len();
    findings.problems.truncate(MAX_REPORTED_PROBLEMS);
    findings.problems = findings.problems.iter().map(|problem| clip_text(problem)).collect();
    if total > MAX_REPORTED_PROBLEMS {
        findings
            .problems
            .push(format!("…и ещё {} нарушений входов", total - MAX_REPORTED_PROBLEMS));
    }
    findings
}

#[cfg(test)]
#[path = "raw_scene_inputs_tests.rs"]
mod tests;
