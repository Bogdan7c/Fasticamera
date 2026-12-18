//! Стадия A: поток кадров одной камеры сцены (`fasticamera-scene-frames-main` / `-secondary`).
//!
//! Поток владеет потребителем очереди «ни одного молча», портом чтения буфера и пулом ячеек. Он вынимает кадр,
//! решает его судьбу по границе сцены ([`SceneGate`]), копирует байты в ячейку, считает CRC и сразу возвращает
//! буфер камере; ячейка уходит стадии B ([`crate::writer_stage`]) одним упорядоченным каналом.
//!
//! # Инварианты
//! * Каждый вынутый из очереди кадр возвращается камере: сразу после копии (`give_back_unused`) или стражем
//!   при ошибке и панике. В руках потока одновременно не больше одного кадра (`held_by_consumer = 1`).
//! * Придержанные до подтверждения границы кадры — КОПИИ в ячейках: камере буфер возвращён сразу, камера не
//!   ждёт решения приложения.
//! * Потеря рекордера (FR69): кадры раньше потерянного пишутся, потерянный и всё после него — нет. Конец
//!   назначается на первом кадре ПОСЛЕ потерянного, на пустом ожидании или на прерывании потока; за это время
//!   все кадры очереди перед потерей уже ушли на запись.
//! * Поток всегда говорит стадии B `StreamClosed` (страж), даже при панике: иначе стадия B не закроется.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::Instant;

use camera_contract::frame_passport::StreamPassport;
use frame_journal::record::{BaseRecord, EventRecord, SceneFrameNotRecordedReason};
use raw_frame_stream::{
    DefectReason, LosslessFrames, LosslessPoll, StreamDefect, StreamInterruption, StreamInterruptionCause,
};
use raw_series::scene::{FramesNotRecorded, SceneEnding, SceneFrameHeader, SceneStream};
use raw_series::{BufferLayout, FrameHeader, InterruptionCause, SkipReason};

use crate::cells::{CellPoll, CellPool, PreparedFrame};
use crate::frame_staging::{FrameStaging, camera_loss_of, collect_full_result, stage_through_port};
use crate::frame_timing::{StagePhase, StageTimings, log_stage_costs};
use crate::gate::{DiscardImpact, FrameFate, GateStatus, GateView, LossImpact};
use crate::lease_guard::LeaseGuard;
use crate::ports::FrameBytesPort;
use crate::run_report::StageCosts;
use crate::shared::SceneShared;
use crate::status::CountedEvent;
use crate::stream_change::{frames_discarded_by, interruption_cause_of, journal_stream_of, prepare_change};
use crate::writer_commands::{FrameCommand, WriterCommand};

/// Почему поток кадров прекращает шаги.
enum Stop {
    /// Назначить этот конец сцены (первая причина побеждает в защёлке).
    Ending(SceneEnding),
    /// Конец уже назначен другим потоком: выйти молча.
    AlreadyEnded,
}

type Flow<T = ()> = Result<T, Stop>;

fn write_failed(message: impl Into<String>) -> Stop {
    Stop::Ending(SceneEnding::WriteFailed {
        message: message.into(),
    })
}

/// Кадр, придержанный до подтверждения границы.
struct HeldFrame {
    /// Какой предложенной границе принадлежит кадр.
    epoch: u64,
    header: SceneFrameHeader,
    frame: PreparedFrame,
}

/// Потерянный кадр, из-за которого сцена кончится, когда лягут все кадры перед ним.
#[derive(Debug, Clone, Copy)]
struct PendingLoss {
    sequence: camera_contract::frame_passport::FrameSequence,
    timestamp: camera_contract::capture_result::SensorTimestamp,
    reason: SkipReason,
}

/// Всё, что нужно потоку кадров при запуске.
pub(crate) struct StreamWorkerParts {
    pub(crate) stream: SceneStream,
    pub(crate) lossless: LosslessFrames,
    pub(crate) frame_bytes: Box<dyn FrameBytesPort>,
    pub(crate) pool: CellPool,
    /// Раскладка и паспорт потока, с которыми открыт писатель.
    pub(crate) layout: BufferLayout,
    pub(crate) passport: Arc<StreamPassport>,
    pub(crate) commands: Sender<WriterCommand>,
    pub(crate) shared: Arc<SceneShared>,
    /// Камеры, чьё описание уже лежит в сцене.
    pub(crate) known_cameras: HashSet<String>,
}

/// Страж: при любом выходе из потока (в том числе панике) сообщает стадии B, что потока больше нет.
struct StreamClosedGuard {
    stream: SceneStream,
    commands: Sender<WriterCommand>,
}

impl Drop for StreamClosedGuard {
    fn drop(&mut self) {
        if self.commands.send(WriterCommand::StreamClosed(self.stream)).is_err() {
            tracing::debug!(stream = %self.stream, "рекордер сцены: стадия записи уже закрыта");
        }
    }
}

/// Запускает поток кадров.
/// Поток возвращает цену своей стадии: она копится у потока без замков и отдаётся при выходе.
pub(crate) fn spawn(parts: StreamWorkerParts) -> std::io::Result<JoinHandle<StageCosts>> {
    let name = match parts.stream {
        SceneStream::Main => "fasticamera-scene-frames-main",
        SceneStream::Secondary => "fasticamera-scene-frames-secondary",
    };
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || StreamWorker::new(parts).run())
}

struct StreamWorker {
    stream: SceneStream,
    lossless: LosslessFrames,
    frame_bytes: Box<dyn FrameBytesPort>,
    pool: CellPool,
    layout: BufferLayout,
    passport: Arc<StreamPassport>,
    commands: Sender<WriterCommand>,
    shared: Arc<SceneShared>,
    known_cameras: HashSet<String>,
    held: Vec<HeldFrame>,
    pending_loss: Option<PendingLoss>,
    /// Причина смены потока, которую назвало последнее прерывание; пока кадров нового потока нет — ждёт.
    pending_change_cause: Option<InterruptionCause>,
    /// Кадры сцены, выброшенные из очереди прерываниями с тех пор, как писался прошлый поток; уйдут в заголовок
    /// сегмента, который откроет первый кадр нового потока. Несколько прерываний до этого кадра складываются.
    pending_unrecorded: Option<FramesNotRecorded>,
    last_activity: Instant,
    timings: StageTimings,
}

impl StreamWorker {
    fn new(parts: StreamWorkerParts) -> Self {
        Self {
            stream: parts.stream,
            lossless: parts.lossless,
            frame_bytes: parts.frame_bytes,
            pool: parts.pool,
            layout: parts.layout,
            passport: parts.passport,
            commands: parts.commands,
            shared: parts.shared,
            known_cameras: parts.known_cameras,
            held: Vec::new(),
            pending_loss: None,
            pending_change_cause: None,
            pending_unrecorded: None,
            last_activity: Instant::now(),
            timings: StageTimings::default(),
        }
    }

    fn run(mut self) -> StageCosts {
        let _closed = StreamClosedGuard {
            stream: self.stream,
            commands: self.commands.clone(),
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| self.run_until_stopped()));
        let ending = match outcome {
            Ok(Stop::Ending(ending)) => Some(ending),
            Ok(Stop::AlreadyEnded) => None,
            Err(_) => {
                tracing::error!(stream = %self.stream, "рекордер сцены: паника в потоке кадров");
                Some(SceneEnding::WriteFailed {
                    message: "паника в потоке кадров".to_owned(),
                })
            }
        };
        if let Some(ending) = ending {
            self.shared.latch.decide(ending);
        }
        // Приём выключаем первым делом: камере возвращаются кадры очереди, новые не копятся.
        let stopped = self.lossless.stop_receiving();
        tracing::debug!(stream = %self.stream, returned_unused = stopped.returned_unused, "рекордер сцены: приём выключен");
        let thread = match self.stream {
            SceneStream::Main => "fasticamera-scene-frames-main",
            SceneStream::Secondary => "fasticamera-scene-frames-secondary",
        };
        let costs = self.timings.into_costs();
        log_stage_costs(thread, &costs);
        costs
    }

    fn run_until_stopped(&mut self) -> Stop {
        loop {
            if self.shared.latch.is_ended() {
                return Stop::AlreadyEnded;
            }
            if let Err(stop) = self.step() {
                return stop;
            }
        }
    }

    fn step(&mut self) -> Flow {
        self.settle_held()?;
        self.drain_defects()?;
        match self.lossless.wait_next(self.shared.config.wait_tick()) {
            LosslessPoll::Frame(lease) => {
                self.last_activity = Instant::now();
                // Брак мог случиться, пока мы ждали: он раньше этого кадра по порядку очереди.
                self.drain_defects()?;
                self.on_frame(LeaseGuard::new(lease))
            }
            LosslessPoll::Interrupted(interruption) => self.on_interruption(interruption),
            LosslessPoll::TimedOut => self.on_idle(),
            LosslessPoll::NotReceiving => Err(write_failed("приём кадров выключен посреди сцены")),
        }
    }

    // --- Придержанные кадры ----------------------------------------------------------------------------

    /// Судьба придержанных зависит от границы: подтверждена — уходят на запись, отменена или отказана —
    /// возвращаются в пул. Вторичный поток заодно отбрасывает кадры, которые уже не могут быть началом сцены.
    fn settle_held(&mut self) -> Flow {
        if self.held.is_empty() {
            return Ok(());
        }
        let view = self.shared.gate.view();
        let held = std::mem::take(&mut self.held);
        for frame in held {
            let belongs_to_current_boundary = frame.epoch == view.epoch;
            let verdict = match (view.status, belongs_to_current_boundary) {
                (GateStatus::Confirmed { .. } | GateStatus::Proposed { .. }, true) => {
                    self.verdict_for_held(&frame, &view)
                }
                // Граница отменена, отказана, закрыта или принадлежит другой попытке.
                _ => HeldVerdict::Drop,
            };
            match verdict {
                HeldVerdict::Send => self.send_frame(frame.header, frame.frame)?,
                HeldVerdict::Wait => self.held.push(frame),
                HeldVerdict::Drop => self.pool.put_back(frame.frame),
            }
        }
        Ok(())
    }

    /// Что делать с придержанным кадром при действующей границе. Основной поток после подтверждения пишет все
    /// придержанные; вторичный — только с метки старта основного, а пока её нет, держит лишь кадры новее
    /// последнего кадра основного (старее началом сцены быть не могут).
    fn verdict_for_held(&self, held: &HeldFrame, view: &GateView) -> HeldVerdict {
        let confirmed = matches!(view.status, GateStatus::Confirmed { .. });
        if self.stream == SceneStream::Main {
            return if confirmed {
                HeldVerdict::Send
            } else {
                HeldVerdict::Wait
            };
        }
        let timestamp = held.header.frame.sensor_timestamp;
        match view.main_start {
            Some(start) if timestamp < start => HeldVerdict::Drop,
            Some(_) if confirmed => HeldVerdict::Send,
            Some(_) => HeldVerdict::Wait,
            None if view.last_main_timestamp.is_some_and(|last| timestamp <= last) => HeldVerdict::Drop,
            None => HeldVerdict::Wait,
        }
    }

    // --- Потери ----------------------------------------------------------------------------------------

    fn drain_defects(&mut self) -> Flow {
        for defect in self.lossless.drain_defects() {
            self.note_defect(defect);
        }
        Ok(())
    }

    fn note_defect(&mut self, defect: StreamDefect) {
        let DefectReason::QueueFull = defect.reason;
        self.note_loss(defect.sequence, defect.sensor_timestamp, SkipReason::QueueOverflow);
    }

    /// Учитывает потерю кадра: сцену она портит, только если кадр был бы в сцене.
    fn note_loss(
        &mut self,
        sequence: camera_contract::frame_passport::FrameSequence,
        timestamp: camera_contract::capture_result::SensorTimestamp,
        reason: SkipReason,
    ) {
        match self.shared.gate.classify_loss(self.stream, sequence, timestamp) {
            LossImpact::NotInScene => {}
            LossImpact::RefusesStart => {
                tracing::warn!(
                    sequence = sequence.0,
                    ?reason,
                    "рекордер сцены: кадр потерян до подтверждения границы, старт отказан"
                );
            }
            LossImpact::EndsScene => {
                if self.pending_loss.is_none() {
                    self.announce_loss_in_journal(sequence, timestamp, reason);
                    self.pending_loss = Some(PendingLoss {
                        sequence,
                        timestamp,
                        reason,
                    });
                }
            }
        }
    }

    fn announce_loss_in_journal(
        &self,
        sequence: camera_contract::frame_passport::FrameSequence,
        timestamp: camera_contract::capture_result::SensorTimestamp,
        reason: SkipReason,
    ) {
        let journal_reason = match reason {
            SkipReason::BufferReadFailed => SceneFrameNotRecordedReason::BufferReadFailed,
            // Остальные причины — «рекордер не принял кадр в очередь».
            SkipReason::QueueOverflow | SkipReason::WriteFailed | SkipReason::OutOfSpace => {
                SceneFrameNotRecordedReason::QueueOverflow
            }
        };
        self.shared.journal.emit_base(|| {
            BaseRecord::Event(EventRecord::scene_frame_not_recorded(
                journal_stream_of(self.stream),
                sequence.0,
                timestamp.as_nanos(),
                journal_reason,
            ))
        });
    }

    /// Конец сцены из-за ожидающей потери: все кадры перед потерянным уже отправлены.
    fn end_with_pending_loss(&mut self) -> Flow {
        match self.pending_loss.take() {
            Some(loss) => Err(Stop::Ending(SceneEnding::RecorderLost {
                stream: self.stream,
                sequence: Some(loss.sequence),
                sensor_timestamp: Some(loss.timestamp),
                reason: loss.reason,
            })),
            None => Ok(()),
        }
    }

    // --- Кадр ------------------------------------------------------------------------------------------

    fn on_frame(&mut self, guard: LeaseGuard) -> Flow {
        let passport = guard.lease().passport();
        let (sequence, timestamp, capture) = (passport.sequence, passport.sensor_timestamp, passport.capture);
        let frame_stream = Arc::clone(&passport.stream);
        // Кадр позже потерянного: всё, что было перед потерей, уже отправлено.
        if self.pending_loss.is_some_and(|loss| sequence > loss.sequence) {
            guard.give_back_unused();
            return self.end_with_pending_loss();
        }
        // Устаревшие придержанные кадры вторичного потока не должны занимать места под новые.
        self.settle_held()?;
        let fate = self.shared.gate.decide(
            self.stream,
            sequence,
            timestamp,
            self.held.len(),
            self.shared.config.gate_hold_limit_frames,
        );
        match fate {
            FrameFate::Discard => {
                guard.give_back_unused();
                return Ok(());
            }
            FrameFate::HoldRefused => {
                tracing::warn!(
                    sequence = sequence.0,
                    "рекордер сцены: придержанных кадров больше предела, старт отказан"
                );
                guard.give_back_unused();
                return Ok(());
            }
            FrameFate::HoldLost => {
                guard.give_back_unused();
                self.note_loss(sequence, timestamp, SkipReason::QueueOverflow);
                return self.end_with_pending_loss();
            }
            FrameFate::Hold { .. } | FrameFate::Record => {}
        }
        if fate == FrameFate::Record {
            // Граница подтверждена между шагами: придержанные кадры раньше этого, их порядок записи нельзя
            // нарушить, поэтому они уходят первыми.
            self.settle_held()?;
        }
        // Новый сегмент нужен при новом паспорте и при названном пропуске: кадры, выброшенные прерыванием, называет
        // заголовок сегмента, а дыре внутри сегмента назвать себя нечем. Паспорт после прерывания обычно новый (сессию
        // собирают заново), но от этого сцена не зависит.
        let stream_changed = !Arc::ptr_eq(&frame_stream, &self.passport) || self.pending_unrecorded.is_some();
        if stream_changed {
            if !self.held.is_empty() {
                // Придержанные кадры старой раскладки не дожили до подтверждения: порядок «старые, потом смена»
                // уже не соблюсти. Старт по этой границе отказан, приложение отменит её и повторит.
                self.refuse_start_over_stream_change(&guard);
                guard.give_back_unused();
                return Ok(());
            }
            self.switch_stream(&guard)?;
        }
        let mut frame = self.take_cell()?;
        let staged_at = Instant::now();
        let staging = stage_through_port(
            self.frame_bytes.as_ref(),
            guard.lease(),
            &self.layout,
            self.pool.stager(),
            &mut frame.cell,
        );
        let staged_for = staged_at.elapsed();
        // Капля ответа камеры меряется отдельно и в «подготовку кадра» не входит: фазы не пересекаются.
        let blob_at = Instant::now();
        collect_full_result(guard.lease(), &mut frame.raw_result);
        self.timings.record(StagePhase::WriteBlob, blob_at.elapsed());
        let loss_before = camera_loss_of(guard.lease().camera_loss_before());
        self.timings.record(StagePhase::StageFrame, staged_for);
        // Байты уже в ячейке (или кадр нечитаем): буфер камеры возвращается сразу, не дожидаясь записи.
        guard.give_back_unused();
        if let FrameStaging::Unreadable(message) = staging {
            self.pool.put_back(frame);
            tracing::warn!(sequence = sequence.0, %message, "рекордер сцены: кадр не прочитан");
            self.note_loss(sequence, timestamp, SkipReason::BufferReadFailed);
            return self.end_with_pending_loss();
        }
        let header = SceneFrameHeader {
            frame: FrameHeader {
                sequence,
                sensor_timestamp: timestamp,
                capture,
            },
            camera_loss_before: loss_before,
        };
        match fate {
            FrameFate::Hold { epoch } => self.held.push(HeldFrame { epoch, header, frame }),
            _ => self.send_frame(header, frame)?,
        }
        Ok(())
    }

    fn refuse_start_over_stream_change(&mut self, guard: &LeaseGuard) {
        let passport = guard.lease().passport();
        self.shared
            .gate
            .classify_loss(self.stream, passport.sequence, passport.sensor_timestamp);
        for held in std::mem::take(&mut self.held) {
            self.pool.put_back(held.frame);
        }
    }

    fn send_frame(&mut self, header: SceneFrameHeader, frame: PreparedFrame) -> Flow {
        let command = WriterCommand::Frame(Box::new(FrameCommand {
            stream: self.stream,
            header,
            frame,
        }));
        self.commands
            .send(command)
            .map_err(|_| write_failed("стадия записи остановлена"))
    }

    /// Берёт свободную ячейку; ждёт не дольше `staging_wait_timeout`: дольше значит, что накопитель встал.
    fn take_cell(&mut self) -> Flow<PreparedFrame> {
        let started = Instant::now();
        loop {
            match self.pool.take(self.shared.config.wait_tick()) {
                CellPoll::Cell(frame) => {
                    self.timings.record(StagePhase::WaitForCell, started.elapsed());
                    return Ok(frame);
                }
                CellPoll::WriterStopped => return Err(write_failed("стадия записи остановилась")),
                CellPoll::Pending => {
                    if self.shared.latch.is_ended() {
                        return Err(Stop::AlreadyEnded);
                    }
                    if started.elapsed() >= self.shared.config.staging_wait_timeout() {
                        return Err(write_failed(format!(
                            "запись не вернула ячейку за {} мс: накопитель встал",
                            self.shared.config.staging_wait_timeout_ms
                        )));
                    }
                }
            }
        }
    }

    /// Первый кадр нового потока: писатель начинает новый сегмент, пул получает новое поколение ячеек.
    fn switch_stream(&mut self, guard: &LeaseGuard) -> Flow {
        let cause = self
            .pending_change_cause
            .take()
            .unwrap_or(InterruptionCause::StreamRestarted);
        let prepared = prepare_change(
            self.stream,
            guard.lease(),
            self.frame_bytes.as_ref(),
            self.shared.descriptions.as_ref(),
            &mut self.known_cameras,
            cause,
            self.pending_unrecorded.take(),
        )
        .map_err(|error| write_failed(error.to_string()))?;
        self.commands
            .send(WriterCommand::ChangeStream(Box::new(prepared.request)))
            .map_err(|_| write_failed("стадия записи остановлена"))?;
        let reply = prepared
            .reply
            .recv_timeout(self.shared.config.staging_wait_timeout())
            .map_err(|_| write_failed("стадия записи не ответила на смену потока"))?;
        let stager = reply.map_err(|message| write_failed(format!("писатель отказал в смене потока: {message}")))?;
        self.pool.begin_generation(stager);
        self.layout = prepared.layout;
        self.passport = prepared.passport;
        Ok(())
    }

    // --- Прерывание потока и тишина ----------------------------------------------------------------------

    fn on_interruption(&mut self, interruption: StreamInterruption) -> Flow {
        // Брак очереди раньше прерывания по порядку: его надо принять до расчёта номеров выброшенных кадров (брак
        // сдвигает счёт номеров) и до решения «потеря раньше прерывания».
        self.drain_defects()?;
        // Потеря раньше прерывания: сцена кончается ей, а не обрывом.
        self.end_with_pending_loss()?;
        if interruption.cause == StreamInterruptionCause::StreamEnded {
            return Err(Stop::Ending(SceneEnding::CameraInterrupted {
                cause: interruption_cause_of(interruption.cause),
            }));
        }
        // Перезапуск потока или переход на тёплую камеру — не конец: сцена продолжится новым сегментом.
        if self.shared.gate.view().status != GateStatus::Closed {
            self.shared.status.count(CountedEvent::FramesDiscardedOnStreamChange(
                interruption.discarded_in_queue as u64,
            ));
        }
        self.note_discarded_frames(&interruption)?;
        self.pending_change_cause = Some(interruption_cause_of(interruption.cause));
        self.last_activity = Instant::now();
        Ok(())
    }

    /// Выброшенные прерыванием кадры очереди: если они входили в сцену, пропуск становится явным. Журнал узнаёт о нём
    /// сразу, сегмент — когда первый кадр нового потока откроет его (`pending_unrecorded`).
    fn note_discarded_frames(&mut self, interruption: &StreamInterruption) -> Flow {
        let discarded = frames_discarded_by(interruption).map_err(|error| write_failed(error.to_string()))?;
        let Some(discarded) = discarded else {
            return Ok(());
        };
        match self
            .shared
            .gate
            .classify_discarded_on_stream_change(self.stream, discarded)
        {
            DiscardImpact::NotInScene => {}
            DiscardImpact::RefusesStart => {
                tracing::warn!(
                    first_sequence = discarded.first_sequence.0,
                    last_sequence = discarded.last_sequence.0,
                    "рекордер сцены: смена потока выбросила кадры начала сцены, старт отказан"
                );
            }
            DiscardImpact::Gap(gap) => {
                self.announce_discarded_in_journal(gap);
                self.pending_unrecorded = Some(match self.pending_unrecorded.take() {
                    Some(earlier) => earlier.followed_by(gap),
                    None => gap,
                });
            }
        }
        Ok(())
    }

    fn announce_discarded_in_journal(&self, gap: FramesNotRecorded) {
        self.shared.journal.emit_base(|| {
            BaseRecord::Event(EventRecord::scene_frames_discarded(
                journal_stream_of(self.stream),
                gap.first_sequence.0,
                gap.last_sequence.0,
                gap.count.get(),
                SceneFrameNotRecordedReason::StreamChanged,
            ))
        });
    }

    /// Пустое ожидание: очередь пуста, значит все кадры перед потерей уже лежат в сцене; заодно проверка, не
    /// встала ли камера (на паузе и до подтверждения границы тишина — норма).
    fn on_idle(&mut self) -> Flow {
        self.end_with_pending_loss()?;
        let recording = matches!(self.shared.gate.view().status, GateStatus::Confirmed { .. });
        if self.shared.gate.is_paused() || !recording {
            self.last_activity = Instant::now();
            return Ok(());
        }
        if self.last_activity.elapsed() >= self.shared.config.frame_stall_timeout() {
            return Err(Stop::Ending(SceneEnding::CameraInterrupted {
                cause: InterruptionCause::Other {
                    message: format!(
                        "кадры не приходили {} мс подряд, поток не сообщил о прерывании",
                        self.shared.config.frame_stall_timeout_ms
                    ),
                },
            }));
        }
        Ok(())
    }
}

/// Что делать с придержанным кадром после решения о границе.
enum HeldVerdict {
    Send,
    Wait,
    Drop,
}
