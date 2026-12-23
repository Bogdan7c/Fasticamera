//! Рабочая ручка сцены [`PreparedScene`]: то, чем приложение управляет сценой от подготовки до остановки.
//!
//! Ручка не пишет сама: она двигает границу ([`crate::gate`]), отправляет команды стадии B и читает снимок.
//! Владение данными остаётся у потоков: писатель — у стадии B, очередь кадров — у потока кадров.
//!
//! # Закрытие в два шага (E85)
//! `stop(reason)` останавливает кадры, датчики и звук и возвращает [`StoppedScene`]; приложение закрывает журнал
//! и зовёт `StoppedScene::finish(...)`. Если ручку бросили без `stop`, сцена закрывается сама без журнала
//! (`Drop`), чтобы манифест не остался «идёт».

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use camera_contract::frame_passport::FrameSequence;
use frame_journal::record::{BaseRecord, EventRecord, SceneJournalId};
use raw_series::scene::{JournalAtClosing, MemoryKept, MemoryReset, SceneEnding, SceneId, SceneStream};
use shell_contract::clock::BoottimeNanos;

use crate::gate::{GateError, PauseError};
use crate::parts::ScenePorts;
use crate::ports::StreamLossTotals;
use crate::reference_lane::{ReferenceInput, ReferenceLane, ReferenceTally};
use crate::run_report::{RecorderCosts, RecorderRunReport, StageCosts};
use crate::shared::SceneShared;
use crate::status::SceneSnapshot;
use crate::stopped::StoppedScene;
use crate::writer_commands::{AudioSender, SceneClosed, WriterCommand};
use crate::writer_stage::{FramesWriter, WriterExit};

/// Кто просит остановить сцену.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Человек или сценарий.
    ByUser,
    /// Приложение уходит в фон (камеру заберёт система).
    AppBackgrounded,
}

/// Сцену остановить не удалось.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StopError {
    /// Поток записи упал вне защиты от паники: писателя вернуть некому, итог сцены не записать.
    #[error("поток записи сцены завершился аварийно: писатель потерян, итог сцены не записан")]
    WriterLost,
}

/// Всё, что подготовка передаёт готовой ручке.
pub(crate) struct SceneLaunch {
    pub(crate) scene_id: SceneId,
    pub(crate) directory: PathBuf,
    pub(crate) journal_id: SceneJournalId,
    pub(crate) shared: Arc<SceneShared>,
    pub(crate) commands: Sender<WriterCommand>,
    pub(crate) audio_queued_items: Arc<AtomicUsize>,
    pub(crate) writer_thread: JoinHandle<WriterExit>,
    pub(crate) frame_threads: Vec<(SceneStream, JoinHandle<StageCosts>)>,
    pub(crate) scenes_ports: ScenePorts,
    pub(crate) losses_at_start: StreamLossTotals,
    pub(crate) reference_lane: Option<ReferenceLane>,
}

/// Что остаётся после остановки потоков: писатель и итог их работы.
pub(crate) struct JoinedScene {
    pub(crate) writer: FramesWriter,
    pub(crate) run_report: RecorderRunReport,
    /// `None` — дорожки эталонов в сцене не было.
    pub(crate) reference_tally: Option<ReferenceTally>,
}

/// Подготовленная и идущая сцена.
pub struct PreparedScene {
    scene_id: SceneId,
    directory: PathBuf,
    journal_id: SceneJournalId,
    shared: Arc<SceneShared>,
    commands: Sender<WriterCommand>,
    audio_queued_items: Arc<AtomicUsize>,
    audio_taken: bool,
    writer_thread: Option<JoinHandle<WriterExit>>,
    frame_threads: Vec<(SceneStream, JoinHandle<StageCosts>)>,
    ports: ScenePorts,
    losses_at_start: StreamLossTotals,
    reference_lane: Option<ReferenceLane>,
}

impl PreparedScene {
    pub(crate) fn launched(launch: SceneLaunch) -> Self {
        Self {
            scene_id: launch.scene_id,
            directory: launch.directory,
            journal_id: launch.journal_id,
            shared: launch.shared,
            commands: launch.commands,
            audio_queued_items: launch.audio_queued_items,
            audio_taken: false,
            writer_thread: Some(launch.writer_thread),
            frame_threads: launch.frame_threads,
            ports: launch.scenes_ports,
            losses_at_start: launch.losses_at_start,
            reference_lane: launch.reference_lane,
        }
    }

    pub fn scene_id(&self) -> &SceneId {
        &self.scene_id
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Снимок состояния для экрана и сценария; читается без ожидания.
    pub fn snapshot(&self) -> SceneSnapshot {
        self.shared.status.snapshot()
    }

    // --- Граница S (E98) -----------------------------------------------------------------------------------

    /// Предлагает границу: кадры с номером ≥ `from` придерживаются до `confirm_gate` или `cancel_gate`.
    pub fn propose_gate(&self, from: FrameSequence) -> Result<(), GateError> {
        self.shared.gate.propose(from)
    }

    /// Подтверждает границу: придержанные кадры уходят на запись, дальше пишется всё. Событие `scene_started`
    /// встаёт в журнал раньше любой записи.
    pub fn confirm_gate(&self, from: FrameSequence) -> Result<(), GateError> {
        let warm_up_nanos = u64::try_from(self.shared.config.warm_up().as_nanos()).unwrap_or(u64::MAX);
        self.shared.gate.confirm_with(from, || {
            self.shared
                .journal
                .emit_base(|| BaseRecord::Event(EventRecord::scene_started(self.journal_id, from.0, warm_up_nanos)));
        })
    }

    /// Отменяет предложенную границу: придержанное возвращается пулу; приложение предложит новую.
    pub fn cancel_gate(&self, from: FrameSequence) -> Result<(), GateError> {
        self.shared.gate.cancel(from)
    }

    // --- Пауза ---------------------------------------------------------------------------------------------

    /// Пауза записи. Кадры на паузе не пишутся (не конец сцены); датчики и звук пишутся и дальше, их строки
    /// просто попадают между сегментами кадров.
    pub fn pause(&self, at: BoottimeNanos) -> Result<(), PauseError> {
        // Флаг раньше команды: кадры, пришедшие после флага, потока кадров уже не покидают.
        self.shared.gate.begin_pause()?;
        self.send(WriterCommand::Pause { at })
            .map_err(|_| PauseError::SceneEnded)
    }

    /// Продолжение записи: каждый поток открывает новый сегмент с пометкой «после паузы».
    pub fn resume(&self, at: BoottimeNanos) -> Result<(), PauseError> {
        self.shared.gate.check_resumable()?;
        // Команда раньше снятия флага: кадры после снятия в канале стоят позже команды.
        self.send(WriterCommand::Resume { at })
            .map_err(|_| PauseError::SceneEnded)?;
        self.shared.gate.end_pause();
        Ok(())
    }

    // --- Звук и память -------------------------------------------------------------------------------------

    /// Вход звука; выдаётся один раз (один микрофон — один вход). Повторный вызов — `None`.
    pub fn take_audio_sender(&mut self) -> Option<AudioSender> {
        if self.audio_taken {
            return None;
        }
        self.audio_taken = true;
        Some(AudioSender::new(
            self.commands.clone(),
            Arc::clone(&self.audio_queued_items),
            self.shared.config.audio_queue_blocks.get(),
        ))
    }

    /// Вход дорожки кадров-эталонов; `None` — дорожку не просили или она не открылась.
    pub fn reference_input(&self) -> Option<ReferenceInput> {
        self.reference_lane.as_ref().map(ReferenceLane::input)
    }

    /// Запись сброса памяти алгоритма на кадре (E99). Строка встаёт в тот же упорядоченный канал, что и кадры.
    pub fn record_memory_reset(&self, reset: MemoryReset) -> Result<(), SceneClosed> {
        self.send(WriterCommand::MemoryReset(reset))
    }

    /// Запись «память сохранена» (владелец не сбрасывается: вход не менялся).
    pub fn record_memory_kept(&self, kept: MemoryKept) -> Result<(), SceneClosed> {
        self.send(WriterCommand::MemoryKept(kept))
    }

    fn send(&self, command: WriterCommand) -> Result<(), SceneClosed> {
        self.commands.send(command).map_err(|_| SceneClosed)
    }

    // --- Остановка -----------------------------------------------------------------------------------------

    /// Останавливает сцену. Если рекордер уже закончил её сам (потеря, предел, накопитель), причина остаётся
    /// его: первая назначенная причина побеждает.
    pub fn stop(mut self, reason: StopReason) -> Result<StoppedScene, StopError> {
        let requested = match reason {
            StopReason::ByUser => SceneEnding::Stopped,
            StopReason::AppBackgrounded => SceneEnding::AppBackgrounded,
        };
        self.shared.latch.decide(requested);
        let joined = self.join_threads().ok_or(StopError::WriterLost)?;
        Ok(self.stopped_with(joined))
    }

    /// Дожидается всех потоков, забирает писателя и то, что потоки насчитали. `None` — поток записи упал вне защиты.
    /// Упавший поток кадров не мешает: его цена остаётся «не измерено».
    fn join_threads(&mut self) -> Option<JoinedScene> {
        let mut costs = RecorderCosts::default();
        for (stream, handle) in self.frame_threads.drain(..) {
            match handle.join() {
                Ok(stage) => match stream {
                    SceneStream::Main => costs.main = stage,
                    SceneStream::Secondary => costs.secondary = Some(stage),
                },
                Err(_) => tracing::error!(%stream, "рекордер сцены: поток кадров упал при закрытии"),
            }
        }
        // Дорожка эталонов дописывает присланное и отдаёт писателя на печать.
        let reference = self.reference_lane.take().and_then(ReferenceLane::close);
        let handle = self.writer_thread.take()?;
        match handle.join() {
            Ok(mut exit) => {
                let reference_tally = reference.map(|lane| {
                    exit.writer.adopt_reference_track(lane.writer);
                    lane.tally
                });
                costs.writer = exit.report.costs;
                Some(JoinedScene {
                    writer: exit.writer,
                    reference_tally,
                    run_report: RecorderRunReport {
                        costs,
                        sensors: exit.report.sensors,
                    },
                })
            }
            Err(_) => {
                tracing::error!("рекордер сцены: поток записи упал при закрытии, писатель потерян");
                None
            }
        }
    }

    fn stopped_with(&self, joined: JoinedScene) -> StoppedScene {
        let ending = self.shared.latch.ending().unwrap_or(SceneEnding::Stopped);
        StoppedScene::new(
            joined,
            ending,
            self.scene_id.clone(),
            self.directory.clone(),
            Arc::clone(&self.shared),
            self.ports.clone(),
            self.losses_at_start,
        )
    }
}

impl Drop for PreparedScene {
    /// Ручку бросили без `stop`: потоки останавливаются, сцена закрывается без журнала, чтобы манифест не
    /// остался со статусом «идёт».
    fn drop(&mut self) {
        if self.writer_thread.is_none() {
            return;
        }
        self.shared.latch.decide(SceneEnding::WriteFailed {
            message: "сцену бросили без закрытия".to_owned(),
        });
        if let Some(joined) = self.join_threads() {
            // `StoppedScene` сам закроет сцену в своём `Drop` без журнала.
            drop(self.stopped_with(joined));
        }
    }
}

/// Пустой журнал для закрытия брошенной сцены.
pub(crate) fn abandoned_journal() -> JournalAtClosing {
    JournalAtClosing::Missing {
        reason: "сцену закрыли без журнала".to_owned(),
    }
}
