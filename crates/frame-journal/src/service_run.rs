//! Журнал прогона внутри службы журнала: открыть по точному пути, отдать это место записи видео, закрыть и вернуть
//! прежнее желаемое состояние. Дочерний модуль `service`: состояние службы остаётся под её замком.

use std::path::PathBuf;

use super::{JournalService, ServiceState};
use crate::directory::JournalPlacement;
use crate::layer::JournalDesired;
use crate::outcome::{BeginOutcome, EndOutcome, JournalFailure};
use crate::recording::{JournalStartDetails, RecordingSubject};
use crate::run_journal::{RunCloseOutcome, RunJournalPath, RunJournalStart, RunOpenOutcome};

/// Прогон, который держит журнал.
pub(super) struct RunHold {
    /// Что вернуть после прогона; сюда же складываются желания, пришедшие во время него.
    pub(super) restore: JournalDesired,
    stage: RunStage,
}

enum RunStage {
    /// Место обещано записи видео, файла ещё нет.
    Reserved(RunJournalPath),
    /// Файл открыт самим прогоном (без видео).
    OpenByRun,
    /// Файл открыт записью видео; закроет его она.
    OpenByVideo,
    /// Запись видео закончила файл прогона.
    Finished(EndOutcome),
}

impl RunHold {
    /// Куда класть журнал записи `subject`: обещанное место достаётся только записи видео.
    pub(super) fn placement_for(&self, subject: &RecordingSubject) -> Option<JournalPlacement> {
        match (&self.stage, subject) {
            (RunStage::Reserved(path), RecordingSubject::Video(_)) => Some(placement_of(path)),
            _ => None,
        }
    }

    pub(super) fn note_video_opened(&mut self) {
        self.stage = RunStage::OpenByVideo;
    }

    pub(super) fn note_video_finished(&mut self, outcome: &EndOutcome) {
        if matches!(self.stage, RunStage::OpenByVideo) {
            self.stage = RunStage::Finished(outcome.clone());
        }
    }

    /// Файл открыт самим прогоном: чужой конец записи его не закрывает.
    pub(super) fn owns_open_file(&self) -> bool {
        matches!(self.stage, RunStage::OpenByRun)
    }
}

fn placement_of(path: &RunJournalPath) -> JournalPlacement {
    JournalPlacement::Directory {
        directory: path.directory.clone(),
        file_stem: path.file_stem.clone(),
    }
}

impl JournalService {
    /// Открывает журнал прогона без видео сразу. `desired` — слои прогона.
    pub fn open_run_journal(
        &self,
        start: RunJournalStart,
        path: &RunJournalPath,
        desired: JournalDesired,
    ) -> RunOpenOutcome {
        let mut state = self.lock_state();
        if let Some(refused) = self.hold_for_run(&mut state, desired, RunStage::OpenByRun) {
            return refused;
        }
        let details = JournalStartDetails {
            app: start.app,
            device: start.device,
            subject: RecordingSubject::Run,
            placement: placement_of(path),
            settings: start.settings,
            thermal_at_start: start.thermal_at_start,
            power_at_start: start.power_at_start,
            performance_hint: start.performance_hint,
        };
        match self.begin_locked(&mut state, details) {
            BeginOutcome::Started { path } => RunOpenOutcome::Opened { path },
            BeginOutcome::Failed(failure) => self.abandon_run(&mut state, failure),
            // Служба включена и не пишет (проверено выше): сюда попадает только незапустившийся поток записи.
            BeginOutcome::Off | BeginOutcome::AlreadyRecording => {
                self.abandon_run(&mut state, JournalFailure::WriterUnavailable)
            }
        }
    }

    /// Обещает место прогона ближайшей записи видео и включает слои `desired`.
    pub fn reserve_run_journal(&self, path: &RunJournalPath, desired: JournalDesired) -> RunOpenOutcome {
        let mut state = self.lock_state();
        if let Some(refused) = self.hold_for_run(&mut state, desired, RunStage::Reserved(path.clone())) {
            return refused;
        }
        RunOpenOutcome::Reserved { path: path.file_path() }
    }

    /// Закрывает журнал прогона и возвращает прежнее желаемое состояние.
    pub fn close_run_journal(&self) -> RunCloseOutcome {
        let mut state = self.lock_state();
        let Some(run) = state.run.as_ref() else {
            return RunCloseOutcome::NoRun;
        };
        let outcome = match &run.stage {
            RunStage::OpenByVideo => return RunCloseOutcome::VideoStillRecording,
            RunStage::OpenByRun => {
                let ended_ns = self.shared.now_ns();
                let outcome = self.finish_recording(&state, ended_ns);
                state.recording_path = None;
                RunCloseOutcome::Closed(outcome)
            }
            RunStage::Reserved(_) => RunCloseOutcome::NeverWritten,
            RunStage::Finished(outcome) => RunCloseOutcome::Closed(outcome.clone()),
        };
        if let Some(run) = state.run.take() {
            self.apply(&mut state, run.restore);
        }
        outcome
    }

    /// Путь файла, который пишется сейчас.
    pub fn recording_path(&self) -> Option<PathBuf> {
        self.lock_state().recording_path.clone()
    }

    /// Включает слои прогона и запоминает, что вернуть. `Some` — отказ, состояние не тронуто (или возвращено).
    fn hold_for_run(
        &self,
        state: &mut ServiceState,
        desired: JournalDesired,
        stage: RunStage,
    ) -> Option<RunOpenOutcome> {
        if state.run.is_some() || state.recording_path.is_some() {
            return Some(RunOpenOutcome::Busy);
        }
        state.run = Some(RunHold {
            restore: state.applied,
            stage,
        });
        self.apply(state, desired);
        if state.applied.enabled {
            None
        } else {
            Some(self.abandon_run(state, JournalFailure::WriterUnavailable))
        }
    }

    fn abandon_run(&self, state: &mut ServiceState, failure: JournalFailure) -> RunOpenOutcome {
        if let Some(run) = state.run.take() {
            self.apply(state, run.restore);
        }
        RunOpenOutcome::Failed(failure)
    }
}
