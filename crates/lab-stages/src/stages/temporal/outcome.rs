//! Исход кадра временного слоя (`TemporalOutcome`) → исход стадии стенда ([`StageFrameOutcome`]). Причины учёта
//! уходят как есть (их словами называет окно), пробел фактов стенда — своими словами.

use denoise_model::{MemoryResetCause, RestartReason};
use denoise_vulkan::TemporalOutcome;

use super::facts_mapping::FactsGap;
use crate::facts::{StageFrameOutcome, StageRestart};

/// Исход стадии по исходу слоя и пробелу фактов того же кадра. Пробел назван, только если память начата заново
/// именно им (явный сброс обёртки); первый кадр или перемотка — причина учёта, она важнее.
pub(super) fn stage_outcome(outcome: &TemporalOutcome, gap: Option<&FactsGap>) -> StageFrameOutcome {
    match outcome {
        TemporalOutcome::NoFrameYet => StageFrameOutcome::NoFrameYet,
        TemporalOutcome::Folded { skipped_frames, .. } => StageFrameOutcome::Folded {
            skipped_frames: *skipped_frames,
        },
        TemporalOutcome::Restarted(RestartReason::Requested(MemoryResetCause::Explicit)) if gap.is_some() => {
            StageFrameOutcome::Restarted(StageRestart::FactsGap(gap.map(FactsGap::describe).unwrap_or_default()))
        }
        TemporalOutcome::Restarted(reason) => StageFrameOutcome::Restarted(StageRestart::Memory(reason.clone())),
        TemporalOutcome::Refused(refusal) => StageFrameOutcome::Refused {
            reason: refusal.to_string(),
        },
        TemporalOutcome::Failed => StageFrameOutcome::Failed,
    }
}

#[cfg(test)]
mod tests {
    use denoise_vulkan::TemporalRefusal;

    use super::*;

    #[test]
    fn gap_is_named_only_when_it_caused_the_restart() {
        let gap = FactsGap::MotionNotAsked("у серии нет профиля движения".to_owned());
        let explicit = TemporalOutcome::Restarted(RestartReason::Requested(MemoryResetCause::Explicit));
        assert_eq!(
            stage_outcome(&explicit, Some(&gap)),
            StageFrameOutcome::Restarted(StageRestart::FactsGap(
                "движение камеры не известно — у серии нет профиля движения".to_owned()
            ))
        );
        // Первый кадр важнее пробела: память начата бы и без него.
        let first = TemporalOutcome::Restarted(RestartReason::FirstFrame);
        assert_eq!(
            stage_outcome(&first, Some(&gap)),
            StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::FirstFrame))
        );
        // Явный сброс без пробела (кнопка стенда) — причина учёта.
        assert_eq!(
            stage_outcome(&explicit, None),
            StageFrameOutcome::Restarted(StageRestart::Memory(RestartReason::Requested(
                MemoryResetCause::Explicit
            )))
        );
    }

    #[test]
    fn fold_refusal_and_failure_keep_their_meaning() {
        assert_eq!(
            stage_outcome(
                &TemporalOutcome::Folded {
                    alignment: denoise_model::FoldAlignment::AssumedStatic,
                    skipped_frames: 3
                },
                None
            ),
            StageFrameOutcome::Folded { skipped_frames: 3 }
        );
        let refused = stage_outcome(&TemporalOutcome::Refused(TemporalRefusal::FactsMissing), None);
        assert!(
            matches!(&refused, StageFrameOutcome::Refused { reason } if reason.contains("факты кадра не поданы")),
            "{refused:?}"
        );
        assert_eq!(stage_outcome(&TemporalOutcome::Failed, None), StageFrameOutcome::Failed);
        assert_eq!(
            stage_outcome(&TemporalOutcome::NoFrameYet, None),
            StageFrameOutcome::NoFrameYet
        );
    }
}
