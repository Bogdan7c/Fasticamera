//! Защёлка конца сцены: сцена кончается ОДНОЙ причиной, и первая назначенная причина побеждает (FR69).
//!
//! Конец могут назначить разные потоки: стадия A (потеря рекордера, обрыв камеры), стадия B (предел объёма,
//! накопитель) и приложение (`stop`). Защёлка не даёт им перезаписать друг друга: «кончилось по пределу, и тут
//! же человек нажал стоп» остаётся пределом, а не превращается в стоп.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use frame_journal::record::SceneEndReason;
use raw_series::scene::SceneEnding;

/// Ответ защёлки на попытку назначить конец.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndOutcome {
    /// Эта причина стала причиной конца сцены.
    Decided,
    /// Конец уже назначен раньше; эта причина проигнорирована (остаётся первая).
    AlreadyEnded,
}

/// Защёлка конца сцены. Читается на каждом шаге потоков — дёшево (атомарный флаг без замка).
#[derive(Debug, Default)]
pub(crate) struct EndLatch {
    ended: AtomicBool,
    ending: Mutex<Option<SceneEnding>>,
}

impl EndLatch {
    /// Назначает конец сцены; первая причина остаётся навсегда.
    pub(crate) fn decide(&self, ending: SceneEnding) -> EndOutcome {
        let mut slot = self.ending.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return EndOutcome::AlreadyEnded;
        }
        tracing::info!(?ending, "рекордер сцены: назначен конец сцены");
        *slot = Some(ending);
        // Флаг выставляется после причины: поток, увидевший флаг, находит причину на месте.
        self.ended.store(true, Ordering::Release);
        EndOutcome::Decided
    }

    /// Назначен ли конец (потоки кадров и датчиков заканчивают работу).
    pub(crate) fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    /// Причина конца; `None` — сцена идёт.
    pub(crate) fn ending(&self) -> Option<SceneEnding> {
        self.ending.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Слово журнала для причины конца сцены (журнал — лист графа и формата сцены не знает).
pub(crate) fn journal_reason(ending: &SceneEnding) -> SceneEndReason {
    match ending {
        SceneEnding::Stopped => SceneEndReason::Stopped,
        SceneEnding::SizeLimit => SceneEndReason::SizeLimit,
        SceneEnding::OutOfSpace => SceneEndReason::OutOfSpace,
        SceneEnding::RecorderLost { .. } => SceneEndReason::RecorderLost,
        SceneEnding::WriteFailed { .. } => SceneEndReason::WriteFailed,
        SceneEnding::CameraInterrupted { .. } => SceneEndReason::CameraInterrupted,
        SceneEnding::AppBackgrounded => SceneEndReason::AppPaused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_ending_wins_and_later_ones_are_reported_as_ignored() {
        let latch = EndLatch::default();
        assert!(!latch.is_ended());
        assert_eq!(latch.ending(), None);

        assert_eq!(latch.decide(SceneEnding::SizeLimit), EndOutcome::Decided);
        assert_eq!(latch.decide(SceneEnding::Stopped), EndOutcome::AlreadyEnded);

        assert!(latch.is_ended());
        assert_eq!(latch.ending(), Some(SceneEnding::SizeLimit));
    }

    #[test]
    fn journal_words_follow_the_format_endings() {
        assert_eq!(journal_reason(&SceneEnding::Stopped), SceneEndReason::Stopped);
        assert_eq!(journal_reason(&SceneEnding::AppBackgrounded), SceneEndReason::AppPaused);
        assert_eq!(
            journal_reason(&SceneEnding::WriteFailed { message: "x".into() }),
            SceneEndReason::WriteFailed
        );
    }
}
