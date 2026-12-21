//! Счётчики шва ПК: настоящие числа из очереди событий и заглушек, остальное — нули (JNI нет).

use crate::event_link::EventLink;
use shell_contract::diagnostics::{ShellCounters, ShellDiagnostics};

use super::refusal::PlatformFailureCounter;

/// `ShellDiagnostics` ПК. Не пишет в журнал обращений: его опрашивают часто, и это не заглушка
/// службы, а настоящий учёт очереди событий.
pub struct DesktopDiagnostics {
    events: EventLink,
    failures: PlatformFailureCounter,
}

impl DesktopDiagnostics {
    pub fn new(events: EventLink, failures: PlatformFailureCounter) -> Self {
        Self { events, failures }
    }
}

impl ShellDiagnostics for DesktopDiagnostics {
    fn counters(&self) -> ShellCounters {
        let queue = self.events.stats();
        ShellCounters {
            touch_samples_dropped: queue.touch_samples_dropped,
            critical_events_lost: queue.critical_events_lost,
            platform_command_failures: self.failures.count(),
            // JNI-ссылок, Activity и колбэков Kotlin на ПК нет: эти поля честно остаются нулями.
            ..ShellCounters::default()
        }
    }
}
