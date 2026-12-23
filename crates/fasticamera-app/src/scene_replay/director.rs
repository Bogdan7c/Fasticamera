//! Режим съёмки, запись видео и журнал прогона.

use std::path::Path;
use std::sync::{MutexGuard, PoisonError};

use camera_core::CameraState;
use camera_screen::CameraPresence;
use camera_screen::modes::CaptureMode;
use frame_journal::{LayerSet, NotAJournalPath, RecordOrigin, RunCloseOutcome, RunJournalPath, RunOpenOutcome};
use shell_contract::turns::Wait;
use video_contract::RecordingState;

use super::action::{ActionOutcome, HumanAction};
use super::port::HumanActionPort;
use crate::camera_screen_source::ModeKind;
use crate::flight_recorder::{RunCoverage, RunJournalRefusal};
use crate::video_control::PreviewHold;

/// Режим прогона.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Photo,
    Video,
}

impl RunMode {
    fn capture_mode(self) -> CaptureMode {
        match self {
            Self::Photo => CaptureMode::Photo,
            Self::Video => CaptureMode::Video,
        }
    }

    fn mode_kind(self) -> ModeKind {
        match self {
            Self::Photo => ModeKind::Photo,
            Self::Video => ModeKind::Video,
        }
    }
}

/// Готово ли приложение принимать кадры сцены в выбранном режиме.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    /// Чего ждём (для отчёта инструмента).
    Waiting {
        what: &'static str,
    },
}

/// Почему журнал прогона не начат.
#[derive(Debug, thiserror::Error)]
pub enum RunJournalError {
    #[error(transparent)]
    Path(#[from] NotAJournalPath),
    #[error("режим прогона не выбран: сначала enter_mode")]
    ModeNotChosen,
    #[error("запись видео уже идёт и пишет свой журнал: начните журнал прогона до записи")]
    RecordingAlreadyRunning,
    #[error(transparent)]
    Journal(#[from] RunJournalRefusal),
}

/// Порт прогона. Ручка дёшево клонируется; выбранный режим общий у всех ручек одного приложения.
#[derive(Clone)]
pub struct RunDirector {
    port: HumanActionPort,
}

impl RunDirector {
    pub(crate) fn new(port: HumanActionPort) -> Self {
        Self { port }
    }

    /// Просит экран перейти в режим. Не ждёт: переход случится на следующем такте, дождитесь [`Self::is_ready`].
    pub fn enter_mode(&self, mode: RunMode) -> ActionOutcome {
        let outcome = self.port.select_mode(mode.capture_mode(), mode.mode_kind());
        if outcome == ActionOutcome::Applied {
            *self.chosen() = Some(mode);
        }
        outcome
    }

    /// Режим включён, камера стримит, видеопуть взведён (в фото — отпущен).
    pub fn is_ready(&self) -> Readiness {
        let waiting = |what| Readiness::Waiting { what };
        let Some(mode) = *self.chosen() else {
            return waiting("выбор режима (enter_mode)");
        };
        let Ok(screen) = self.port.screen() else {
            return waiting("экран камеры");
        };
        let Some(report) = screen.board.latest() else {
            return waiting("первый кадр экрана");
        };
        if report.state.mode != mode.mode_kind() {
            return waiting("режим на экране");
        }
        if report.presence != CameraPresence::Live {
            return waiting("картинка камеры на экране");
        }
        let streaming = matches!(
            self.port.parts().camera.as_ref().map(|camera| camera.status().state),
            Ok(CameraState::Streaming { .. })
        );
        if !streaming {
            return waiting("поток камеры");
        }
        match (mode, &screen.video) {
            (RunMode::Video, None) => waiting("служба видеозаписи"),
            (RunMode::Video, Some(video)) if !video.is_preview_settled_armed() => waiting("взвод видеопути"),
            (RunMode::Photo, Some(video)) if video.preview_hold() == PreviewHold::Held => {
                waiting("отпускание видеопути")
            }
            (RunMode::Video | RunMode::Photo, _) => Readiness::Ready,
        }
    }

    /// Начинает запись видео и ждёт, пока она пойдёт. Зовётся из работы водителя: время сцены идёт, ожидание только
    /// через очередь ходов.
    pub fn start_video_record(&self, origin: RecordOrigin) -> ActionOutcome {
        match self.port.apply(origin, &HumanAction::RecordStart) {
            ActionOutcome::Applied => self.wait_recording("запись не началась", |state| {
                *state == RecordingState::Recording
            }),
            refused => refused,
        }
    }

    /// Заканчивает запись видео и ждёт, пока файл будет дописан.
    pub fn stop_video_record(&self, origin: RecordOrigin) -> ActionOutcome {
        match self.port.apply(origin, &HumanAction::RecordStop) {
            ActionOutcome::Applied => self.wait_recording("запись не закончилась", |state| {
                matches!(state, RecordingState::Idle | RecordingState::Failed(_))
            }),
            refused => refused,
        }
    }

    /// Как [`Self::stop_video_record`], но записи может и не быть: тогда делать нечего, и это не отказ.
    pub fn stop_video_record_if_running(&self, origin: RecordOrigin) -> ActionOutcome {
        let state = self
            .port
            .screen()
            .ok()
            .and_then(|screen| screen.video.map(|video| video.recording_state()));
        match state {
            None | Some(RecordingState::Idle) => ActionOutcome::Applied,
            Some(RecordingState::Failed(reason)) => ActionOutcome::refused(format!("запись сорвалась: {reason:?}")),
            // Человек сцены уже нажал «стоп»: файл дописывается, второй раз нажимать нельзя.
            Some(RecordingState::Stopping) => self.wait_recording("запись не закончилась", |state| {
                matches!(state, RecordingState::Idle | RecordingState::Failed(_))
            }),
            Some(_) => self.stop_video_record(origin),
        }
    }

    fn wait_recording(&self, what: &str, reached: impl Fn(&RecordingState) -> bool) -> ActionOutcome {
        let timing = self.port.parts().timing;
        let wait = Wait::begin_limited(timing.record_wait);
        loop {
            let state = match self.port.screen() {
                Ok(screen) => screen.video.as_ref().map(|video| video.recording_state()),
                Err(outcome) => return outcome,
            };
            let Some(state) = state else {
                return ActionOutcome::refused("службы видеозаписи нет");
            };
            if reached(&state) {
                return match state {
                    RecordingState::Failed(reason) => ActionOutcome::refused(format!("{what}: сбой {reason:?}")),
                    _ => ActionOutcome::Applied,
                };
            }
            if wait.expired() {
                return ActionOutcome::refused(format!("{what} за {:?}: {state:?}", timing.record_wait));
            }
            wait.pause(timing.record_poll);
        }
    }

    /// Начинает журнал прогона по названному пути (`<каталог>/<имя>.journal.jsonl`) с названными слоями. В фото-режиме
    /// файл открывается сразу; в режиме видео место обещается, и туда ляжет журнал записи — второго не будет.
    ///
    /// # Errors
    /// [`RunJournalError`].
    pub fn begin_run_journal(&self, path: &Path, layers: LayerSet) -> Result<RunOpenOutcome, RunJournalError> {
        let coverage = match (*self.chosen()).ok_or(RunJournalError::ModeNotChosen)? {
            RunMode::Photo => RunCoverage::FromNow,
            RunMode::Video => RunCoverage::FromVideoStart,
        };
        self.open_journal(path, layers, coverage)
    }

    /// То же, но файл открывается сразу в любом режиме: прогон, где запись видео включают действия сцены (или не
    /// включают вовсе), всё равно пишет журнал с начала сцены — как телефон пишет журнал сцены.
    ///
    /// # Errors
    /// [`RunJournalError`].
    pub fn begin_scene_journal(&self, path: &Path, layers: LayerSet) -> Result<RunOpenOutcome, RunJournalError> {
        self.open_journal(path, layers, RunCoverage::SceneFromNow)
    }

    fn open_journal(
        &self,
        path: &Path,
        layers: LayerSet,
        coverage: RunCoverage,
    ) -> Result<RunOpenOutcome, RunJournalError> {
        let path = RunJournalPath::from_file_path(path)?;
        let recording = self
            .port
            .screen()
            .ok()
            .and_then(|screen| screen.video.map(|video| video.recording_state()));
        if matches!(
            recording,
            Some(RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping)
        ) {
            return Err(RunJournalError::RecordingAlreadyRunning);
        }
        Ok(self.port.parts().recorder.open_run_journal(&path, layers, coverage)?)
    }

    /// Закрывает журнал прогона. Идущая запись видео не даёт закрыть: сначала остановите её.
    pub fn end_run_journal(&self) -> RunCloseOutcome {
        self.port.parts().recorder.close_run_journal()
    }

    /// Ставит настройку по пути через точку поверх записанной. Сильнее `settings_change` сцены до конца прогона и
    /// называется `origin: agent` в каждом журнале, начатом после.
    pub fn override_setting(&self, path: &str, value: serde_json::Value) -> ActionOutcome {
        self.port.apply(
            RecordOrigin::Agent,
            &HumanAction::SettingsChange {
                changes: vec![app_config::SettingsLeafChange {
                    path: path.to_owned(),
                    value,
                }],
            },
        )
    }

    fn chosen(&self) -> MutexGuard<'_, Option<RunMode>> {
        self.port
            .parts()
            .chosen_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}
