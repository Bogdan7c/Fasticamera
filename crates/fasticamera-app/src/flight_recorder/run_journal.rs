//! Журнал прогона сцены на ПК: тот же журнал, открытый по названному пути, в любом режиме.

use frame_journal::{
    JournalDesired, LayerSet, RunCloseOutcome, RunJournalPath, RunJournalStart, RunOpenOutcome, SettingsSnapshot,
};

use super::{FlightRecorderLink, LinkState};

/// С какого момента прогона пишется журнал.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunCoverage {
    /// Файл открывается сразу (фото-режим: записи видео не будет).
    FromNow,
    /// Файл открывается сразу и в режиме видео: прогон «как в сцене» пишет журнал с начала сцены, как телефон,
    /// даже если запись видео в ней не включали.
    SceneFromNow,
    /// Путь обещается записи видео: файл откроет она.
    FromVideoStart,
}

/// Журнала в приложении нет.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("журнал недоступен: {reason}")]
pub struct RunJournalRefusal {
    pub reason: String,
}

impl FlightRecorderLink {
    pub(crate) fn open_run_journal(
        &self,
        path: &RunJournalPath,
        layers: LayerSet,
        coverage: RunCoverage,
    ) -> Result<RunOpenOutcome, RunJournalRefusal> {
        let running = match &*self.state {
            LinkState::Running(running) => running,
            LinkState::Unavailable { reason, .. } => {
                return Err(RunJournalRefusal { reason: reason.clone() });
            }
        };
        let desired = JournalDesired::enabled(layers);
        Ok(match coverage {
            RunCoverage::FromVideoStart => running.service.reserve_run_journal(path, desired),
            RunCoverage::FromNow | RunCoverage::SceneFromNow => {
                let mode = if coverage == RunCoverage::SceneFromNow {
                    "scene"
                } else {
                    "photo"
                };
                let environment = running.environment.capture();
                let start = RunJournalStart {
                    app: running.identity.app.clone(),
                    device: running.identity.device.clone(),
                    settings: SettingsSnapshot::new().with_text("mode", mode),
                    thermal_at_start: environment.thermal_at_start,
                    power_at_start: environment.power_at_start,
                    performance_hint: environment.performance_hint,
                };
                running.service.open_run_journal(start, path, desired)
            }
        })
    }

    pub(crate) fn close_run_journal(&self) -> RunCloseOutcome {
        match &*self.state {
            LinkState::Running(running) => running.service.close_run_journal(),
            LinkState::Unavailable { .. } => RunCloseOutcome::NoRun,
        }
    }
}
