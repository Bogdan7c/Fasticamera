//! Перезапуск потока: пересоздать сессию основной камеры (и тёплых/вторичной) при **неизменном** желаемом.
//!
//! Зачем: решения о потоке (CPU-чтение кадров, план пула буферов — E100) принимаются при создании
//! потока, а не на лету. Когда человек включает или выключает «сцену RAW», режим камеры тот же, и
//! `Configure` отвечает `AlreadyInState`, `close_session_if_outdated` сравнивает только
//! `ResolvedStream` и сессию не трогает. Эта команда — явный способ сказать «собери поток заново».
//!
//! Что гарантируется:
//! - [`Desired`](super::commands::Desired) не меняется: цель, режим, намерение съёмки и 3A те же;
//! - во время записи — видео или RAW-сцены — команда запрещена (перестройка оборвала бы её кадры), так же как
//!   смена заднего объектива при `Lock Camera`;
//! - итог различим: `Accepted` — перестройка начата и доведена тем же `reconcile`, что и любая другая
//!   (успех виден по `StreamConfigured` и `Streaming`, сбой — по обычным `StreamConfigurationFailed`,
//!   `Unavailable` и состоянию `Error`); `InvalidState(NothingToRestart)` — камера закрыта, потока нет;
//!   `InvalidState(RestartForbiddenDuringRecording)` — идёт запись.

use std::time::Instant;

use camera_contract::flash::VideoRecordingActivity;

use super::CameraEngine;
use crate::command::{CommandOutcome, InvalidStateReason};
use crate::state::CameraState;

impl CameraEngine {
    /// Решить `RestartStream`: только проверки, ни `Desired`, ни железо не трогаются.
    pub(super) fn decide_restart_stream(&mut self) -> CommandOutcome {
        // Запись важнее: файл или сцена пишется из этих же кадров, пересоздание сессии дало бы дыру.
        if self.video_recording_activity == VideoRecordingActivity::Active {
            return CommandOutcome::InvalidState(InvalidStateReason::RestartForbiddenDuringRecording);
        }
        // Нет сессии (камера закрыта, в фоне, ждёт восстановления, режим не задан) — пересобирать нечего.
        if self.session.is_none() {
            return CommandOutcome::InvalidState(InvalidStateReason::NothingToRestart);
        }
        // Серия и снимок со вспышкой живут на этой сессии; их незавершённые запросы пересоздание бы потеряло.
        if self.three_a.has_active_bracket() {
            return CommandOutcome::InvalidState(InvalidStateReason::BracketInProgress);
        }
        if self.flash.in_progress() {
            return CommandOutcome::InvalidState(InvalidStateReason::FlashInProgress);
        }
        CommandOutcome::Accepted
    }

    /// Выполнить принятый `RestartStream`: закрыть сессии и довести состояние до того же желаемого.
    ///
    /// Устройство остаётся открытым — пересоздаётся только сессия (поток кадров). Тёплые камеры и
    /// вторичная `Dual-Cam` закрываются тоже: у них свои потоки с тем же решением о CPU-чтении, а
    /// `reconcile` поднимет их заново из прежнего спроса.
    pub(super) fn apply_restart_stream(&mut self, now: Instant) {
        let Some((was_streaming, stream)) = self
            .session
            .as_ref()
            .map(|session| (session.repeating.is_some(), session.configured.stream.clone()))
        else {
            // Решение принято на живой сессии; пропала она только при рассинхроне — тогда доводит `reconcile`.
            self.reconcile(now);
            return;
        };
        self.close_secondary_resources();
        self.close_standby_resources();
        self.backend.close_session();
        self.session = None;
        self.end_three_a_stream();
        if was_streaming {
            // Один показанный `Reconfiguring` вместо россыпи промежуточных состояний, как у смены режима.
            self.reconfiguring = true;
            self.transition(CameraState::Reconfiguring { target: stream });
        }
        self.counters.stream_restarts += 1;
        self.reconcile(now);
    }
}
