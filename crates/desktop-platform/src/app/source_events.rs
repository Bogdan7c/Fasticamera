//! События источника кадров в очередь оболочки: нагрев и поворот телефона по ходу материала (`sim-08`).
//!
//! Приложение получает их тем же путём, что на телефоне, — событием оболочки. Источник зовёт из своего потока, а
//! отправка в очередь не блокируется.

use std::sync::Arc;

use camera_source::{SourceEvent, SourceEventListener};
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::SendOutcome;
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalReading, ThermalSource};

use crate::event_link::EventLink;
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Получатель событий источника.
pub struct DesktopSourceEvents {
    events: EventLink,
    /// Нагрев источника: запас до троттлинга едет в событии вместе со статусом.
    thermal: Option<Arc<dyn ThermalSource>>,
    journal: RunJournal,
}

impl DesktopSourceEvents {
    pub fn new(events: EventLink, thermal: Option<Arc<dyn ThermalSource>>, journal: RunJournal) -> Self {
        Self {
            events,
            thermal,
            journal,
        }
    }
}

impl SourceEventListener for DesktopSourceEvents {
    fn deliver(&self, event: SourceEvent) {
        let shell_event = match event {
            SourceEvent::Thermal(status) => ShellEvent::ThermalStatus(ThermalReading {
                status,
                headroom: self.thermal.as_ref().map_or(ThermalHeadroom::Unavailable, |source| {
                    source.headroom(HeadroomForecast::NOW)
                }),
            }),
            SourceEvent::Orientation(orientation) => ShellEvent::DeviceOrientation(orientation),
        };
        let outcome = match self.events.send(shell_event) {
            SendOutcome::Delivered => StubOutcome::Done,
            refused => {
                tracing::warn!(?event, ?refused, "событие источника не принято очередью оболочки");
                StubOutcome::Failed
            }
        };
        self.journal
            .record(StubService::Source, "event", &format!("{event:?}"), outcome);
    }
}
