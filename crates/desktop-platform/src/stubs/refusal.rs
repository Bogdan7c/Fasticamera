//! Общий путь «команда не поддерживается на ПК»: запись в журнал + событие отказа платформы.
//!
//! Контракт `shell-contract::commands`: команды неблокирующие, а если платформа потом не смогла
//! их выполнить, оболочка присылает `ShellEvent::PlatformCommandFailed`. ПК-приложение
//! «подключено» (Activity-аналог есть), поэтому честный ответ на команду без ПК-аналога —
//! `Queued` и следом событие отказа с причиной, а не `NotAttached` (это значит «исполнителя нет»).
//! Если событие не доставлено, итог команды отражает это (`Backpressure` / `NotAttached`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use shell_contract::commands::{CommandOutcome, PlatformCommand, PlatformCommandFailure};
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::SendOutcome;

use crate::event_link::EventLink;

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Сколько команд платформы отклонено заглушками (поле `platform_command_failures` счётчиков шва).
#[derive(Debug, Clone, Default)]
pub struct PlatformFailureCounter {
    count: Arc<AtomicU64>,
}

impl PlatformFailureCounter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Текущее число отказов.
    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    fn increment(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
    }
}

/// Превращает итог отправки события в итог команды платформе.
pub(crate) fn command_outcome_of(delivery: SendOutcome) -> CommandOutcome {
    match delivery {
        SendOutcome::Delivered => CommandOutcome::Queued,
        // Очередь событий полна: команда отброшена, как при переполнении очереди оболочки.
        SendOutcome::CriticalLost | SendOutcome::TouchDropped => CommandOutcome::Backpressure,
        // Получателя нет: маршрутизатор событий завершился, выполнять некому.
        SendOutcome::ReceiverGone => CommandOutcome::NotAttached,
    }
}

/// Отказывает командам, у которых на ПК нет аналога.
#[derive(Clone)]
pub struct CommandRefusals {
    journal: RunJournal,
    events: EventLink,
    failures: PlatformFailureCounter,
}

impl CommandRefusals {
    pub fn new(journal: RunJournal, events: EventLink, failures: PlatformFailureCounter) -> Self {
        Self {
            journal,
            events,
            failures,
        }
    }

    /// Журнал, в который пишут заглушки этой пары.
    pub fn journal(&self) -> &RunJournal {
        &self.journal
    }

    /// Отправляет событие оболочки; потерянное событие не глотается, а попадает в лог.
    pub fn send_event(&self, event: ShellEvent) -> SendOutcome {
        let kind = event.kind().name();
        let delivery = self.events.send(event);
        if delivery != SendOutcome::Delivered {
            tracing::warn!(target: "desktop_platform::stubs", kind, ?delivery, "событие заглушки не доставлено");
        }
        delivery
    }

    /// Записывает обращение как «не поддерживается», шлёт `PlatformCommandFailed` и возвращает итог команды.
    pub fn refuse(
        &self,
        service: StubService,
        call: &str,
        detail: &str,
        command: PlatformCommand,
        reason: &str,
    ) -> CommandOutcome {
        self.journal.record(service, call, detail, StubOutcome::Unsupported);
        self.failures.increment();
        let delivery = self.send_event(ShellEvent::PlatformCommandFailed(PlatformCommandFailure {
            command,
            reason: reason.to_owned(),
        }));
        command_outcome_of(delivery)
    }
}
