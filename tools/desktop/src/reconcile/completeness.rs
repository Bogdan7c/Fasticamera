//! Полнота сверки: что из обещанного не сверено. Чистые функции.

use super::compare::Comparison;
use super::references::{ReferenceStatus, ReferencesReport, ReferencesVerdict};
use super::report::{Gap, Side, SystemReport, SystemVerdict};

/// Всё, что не даёт назвать сверку «сошлась».
///
/// `required` — обязательные системы.
pub(super) fn gaps(comparison: &Comparison, required: &[String], references: &ReferencesReport) -> Vec<Gap> {
    let unpaired = &comparison.unpaired;
    let mut found: Vec<Gap> = comparison
        .systems
        .iter()
        .filter_map(|system| system_gap(system, required))
        .collect();
    if let Some(side) = comparison.answers_unverified {
        found.push(Gap {
            what: "опоздание ответов видеокарты".to_owned(),
            count: 1,
            first_frame: None,
            side,
            reason: "записей answers_taken нет: не сверено".to_owned(),
        });
    }
    if let Some(&first) = unpaired.first() {
        found.push(Gap {
            what: "кадры сцены".to_owned(),
            count: unpaired.len(),
            first_frame: Some(first),
            side: Side::Port,
            reason: "прогон их не подал: короче сцены, оборван или кадр не прочитался".to_owned(),
        });
    }
    found.extend(references_gap(references));
    found
}

/// Необязательная стадия, которой не было у телефона, ничего не обещала; несравнимость — пропуск всегда.
fn system_gap(system: &SystemReport, required: &[String]) -> Option<Gap> {
    let (side, first_frame, reason) = match &system.verdict {
        SystemVerdict::NothingToCompare { lacking, reason } if required.contains(&system.system) => {
            (*lacking, None, reason.clone())
        }
        SystemVerdict::Incomparable { from_frame, reason } => (Side::Both, *from_frame, reason.clone()),
        SystemVerdict::Partial { reason } => (Side::Both, None, reason.clone()),
        SystemVerdict::NothingToCompare { .. }
        | SystemVerdict::Matched
        | SystemVerdict::Diverged
        | SystemVerdict::Explained
        | SystemVerdict::NotRun => return None,
    };
    Some(Gap {
        what: system.system.clone(),
        count: 1,
        first_frame,
        side,
        reason,
    })
}

/// Эталоны без пары у порта или несравнимые. Пропуски самого телефона сюда не входят.
fn references_gap(references: &ReferencesReport) -> Option<Gap> {
    let (side, reason) = match &references.verdict {
        ReferencesVerdict::Partial { reason } => (Side::Port, reason.clone()),
        ReferencesVerdict::Incomparable { reason } => (Side::Both, reason.clone()),
        ReferencesVerdict::Matched | ReferencesVerdict::Diverged | ReferencesVerdict::NothingToCompare { .. } => {
            // Расхождение не отменяет пропусков: они перечисляются и при нём.
            if references.port_missing == 0 {
                return None;
            }
            (Side::Port, "эталоны без пары у порта".to_owned())
        }
    };
    let lost: Vec<_> = references
        .frames
        .iter()
        .filter(|frame| {
            matches!(
                frame.status,
                ReferenceStatus::PortMissing { .. } | ReferenceStatus::Unusable { .. }
            )
        })
        .collect();
    Some(Gap {
        what: "кадры-эталоны".to_owned(),
        // Файл эталонов не читается — списка кадров нет, пропуск один: весь раздел.
        count: lost.len().max(1),
        first_frame: lost.iter().filter_map(|frame| frame.frame).min(),
        side,
        reason,
    })
}
