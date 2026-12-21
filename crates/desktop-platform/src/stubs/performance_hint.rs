//! Подсказки производительности (ADPF): на ПК их нет, служба отвечает `Unsupported` с причиной.

use std::time::Duration;

use shell_contract::performance_hint::{FrameWorkSession, HintThreadId, PerformanceHintError, PerformanceHintService};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

const REASON: &str = "ПК: подсказок производительности системе нет";

/// Заглушка `PerformanceHintService`.
pub struct DesktopPerformanceHints {
    journal: RunJournal,
}

impl DesktopPerformanceHints {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }

    fn unsupported(&self, call: &str, detail: &str) -> PerformanceHintError {
        self.journal
            .record(StubService::PerformanceHints, call, detail, StubOutcome::Unsupported);
        PerformanceHintError::Unsupported {
            reason: REASON.to_owned(),
        }
    }
}

impl PerformanceHintService for DesktopPerformanceHints {
    fn current_thread(&self) -> Result<HintThreadId, PerformanceHintError> {
        Err(self.unsupported("current_thread", ""))
    }

    fn create_session(
        &self,
        threads: &[HintThreadId],
        target: Duration,
    ) -> Result<Box<dyn FrameWorkSession>, PerformanceHintError> {
        let detail = format!("потоков {}, цель {} мкс", threads.len(), target.as_micros());
        Err(self.unsupported("create_session", &detail))
    }
}
