//! Подсказки оператору: на ПК показываются в логе и в журнале прогона.

use shell_contract::commands::CommandOutcome;
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptService};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Заглушка `OperatorPromptService`: текст идёт в `tracing::info!` и в журнал, плашки на экране нет.
///
/// Исход `Queued` честный: подсказку действительно «показали» там, где есть оператор ПК, — в логе.
pub struct DesktopOperatorPrompts {
    journal: RunJournal,
}

impl DesktopOperatorPrompts {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl OperatorPromptService for DesktopOperatorPrompts {
    fn show(&self, prompt: &OperatorPrompt) -> CommandOutcome {
        let text = prompt.describe();
        tracing::info!(target: "desktop_platform::operator_prompt", prompt = %text, "подсказка оператору");
        self.journal
            .record(StubService::OperatorPrompt, "show", &text, StubOutcome::Accepted);
        CommandOutcome::Queued
    }

    fn clear(&self) -> CommandOutcome {
        self.journal
            .record(StubService::OperatorPrompt, "clear", "", StubOutcome::Accepted);
        CommandOutcome::Queued
    }
}
