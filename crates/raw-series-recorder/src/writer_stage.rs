//! Стадия B: поток `fasticamera-scene-writer` — единственный владелец писателя сцены.
//!
//! ```text
//!  поток кадров основной камеры ─┐
//!  поток кадров второй камеры ───┼─▶ [один упорядоченный канал команд] ──▶ SceneWriter ──▶ каталог сцены
//!  вход звука, сбросы памяти ────┘                 ▲ датчики читает сама стадия по таймеру
//!        ▲                                         │
//!        └──────── пул ячеек каждого потока ◀──────┘ (ячейка возвращается после записи)
//! ```
//!
//! # Инварианты
//! * Всё, что попадает в сцену, идёт через ОДИН канал и применяется в порядке отправки.
//! * После первой ошибки накопителя или предела объёма стадия больше не пишет кадры: ячейки, пришедшие
//!   позже, возвращаются в пул и в сцену не попадают. Записанное до сбоя цело (формат это гарантирует).
//!   Конец по причине, которую назначил поток кадров (потеря рекордера, обрыв камеры) или приложение, кадры
//!   в полёте НЕ отбрасывает: они раньше потери и должны лечь в сцену.
//! * Паника не роняет рекордер: ловится на каждой команде и становится концом сцены `WriteFailed`.
//! * Датчики читаются здесь же, и курсор читателя двигается только после записи пачки.
//! * Закрывается стадия сама: когда конец назначен и все потоки кадров сказали, что закончили. Писатель
//!   возвращается наружу, чтобы приложение закрыло журнал и только потом закрыло сцену (E85).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use camera_contract::capture_result::SensorTimestamp;
use frame_journal::JournalSink;
use frame_journal::record::{BaseRecord, EventRecord};
use raw_series::scene::{
    SceneEnding, SceneFrameHeader, SceneFrameOutcome, SceneFrameRef, SceneStream, SceneWriteError, SceneWriter,
};
use raw_series::{DurableWrite, FrameStager};
use shell_contract::clock::BoottimeNanos;

use crate::cells::PreparedFrame;
use crate::config::SceneRecorderConfig;
use crate::end_latch::{EndLatch, journal_reason};
use crate::frame_timing::{WriterPhase, WriterTimings, log_writer_costs};
use crate::run_report::{SensorOutcome, WriterCosts};
use crate::sensor_lane::{SensorLane, is_storage_failure};
use crate::status::{CountedEvent, SharedStatus};
use crate::timed_sink::StorageClock;
use crate::writer_commands::{AudioItem, AudioSender, FrameCommand, StreamChange, WriterCommand};

/// Писатель сцены с приёмником, который можно отдать другому потоку.
pub(crate) type FramesWriter = SceneWriter<Box<dyn DurableWrite + Send>>;

/// Всё, что стадия B получает при запуске.
pub(crate) struct WriterStageParts {
    pub(crate) writer: FramesWriter,
    pub(crate) commands: Receiver<WriterCommand>,
    /// Куда возвращать ячейки каждого потока.
    pub(crate) recycle: BTreeMap<SceneStream, Sender<PreparedFrame>>,
    /// Дорожки датчиков, уже открытых в писателе.
    pub(crate) sensor_lanes: Vec<SensorLane>,
    /// Сколько потоков кадров работает (столько сообщений `StreamClosed` ждать).
    pub(crate) expected_streams: usize,
    pub(crate) latch: Arc<EndLatch>,
    pub(crate) status: Arc<SharedStatus>,
    pub(crate) journal: JournalSink,
    /// Сколько элементов звука стоит в канале (общий счётчик с входом звука).
    pub(crate) audio_queued_items: Arc<AtomicUsize>,
    pub(crate) config: SceneRecorderConfig,
    /// Часы приёмника файла кадров: из них берётся доля накопителя в вызове записи кадра.
    pub(crate) storage_clock: Arc<StorageClock>,
}

/// Что стадия B отдаёт при закрытии.
pub(crate) struct WriterExit {
    pub(crate) writer: FramesWriter,
    /// Цена стадии B и счёт датчиков: дорожки датчиков и их подписки умирают вместе с потоком, поэтому итог
    /// снимается здесь, до этого.
    pub(crate) report: WriterReport,
}

/// То, что стадия B успела посчитать сама.
pub(crate) struct WriterReport {
    pub(crate) costs: WriterCosts,
    pub(crate) sensors: Vec<SensorOutcome>,
}

/// Запускает стадию B.
pub(crate) fn spawn(parts: WriterStageParts) -> io::Result<JoinHandle<WriterExit>> {
    std::thread::Builder::new()
        .name("fasticamera-scene-writer".to_owned())
        .spawn(move || WriterStage::new(parts).run())
}

struct WriterStage {
    writer: FramesWriter,
    commands: Receiver<WriterCommand>,
    recycle: BTreeMap<SceneStream, Sender<PreparedFrame>>,
    sensor_lanes: Vec<SensorLane>,
    expected_streams: usize,
    /// Потоки кадров, сказавшие «закончил»: стадия закрывается, когда ушли все.
    closed_streams: BTreeSet<SceneStream>,
    latch: Arc<EndLatch>,
    status: Arc<SharedStatus>,
    journal: JournalSink,
    audio_queued_items: Arc<AtomicUsize>,
    warm_up: Duration,
    sensor_lead: Duration,
    sensor_poll_period: Duration,
    /// Запись на паузе: кадры в полёте выбрасываются.
    paused: bool,
    /// Стадия перестала писать (накопитель, предел объёма, паника): дальше только возвращает ячейки.
    stopped_writing: bool,
    first_main_timestamp: Option<SensorTimestamp>,
    warm_up_end_marked: bool,
    sensors_started: bool,
    last_main_sequence: Option<u64>,
    timings: WriterTimings,
    storage_clock: Arc<StorageClock>,
}

impl WriterStage {
    fn new(parts: WriterStageParts) -> Self {
        Self {
            writer: parts.writer,
            commands: parts.commands,
            recycle: parts.recycle,
            sensor_lanes: parts.sensor_lanes,
            expected_streams: parts.expected_streams,
            closed_streams: BTreeSet::new(),
            latch: parts.latch,
            status: parts.status,
            journal: parts.journal,
            audio_queued_items: parts.audio_queued_items,
            warm_up: parts.config.warm_up(),
            sensor_lead: parts.config.sensor_lead(),
            sensor_poll_period: parts.config.sensor_poll_period(),
            paused: false,
            stopped_writing: false,
            first_main_timestamp: None,
            warm_up_end_marked: false,
            sensors_started: false,
            last_main_sequence: None,
            timings: WriterTimings::default(),
            storage_clock: parts.storage_clock,
        }
    }

    fn run(mut self) -> WriterExit {
        let mut next_sensor_poll = Instant::now() + self.sensor_poll_period;
        loop {
            let wait = next_sensor_poll.saturating_duration_since(Instant::now());
            match self.commands.recv_timeout(wait) {
                Ok(command) => self.apply_guarded(command),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    // Все отправители ушли, а конец не назначен: сцену бросили без закрытия.
                    self.latch.decide(SceneEnding::WriteFailed {
                        message: "сцену бросили без закрытия: канал записи закрыт".to_owned(),
                    });
                    break;
                }
            }
            if Instant::now() >= next_sensor_poll {
                self.poll_sensors();
                next_sensor_poll = Instant::now() + self.sensor_poll_period;
            }
            if self.latch.is_ended() && self.closed_streams.len() >= self.expected_streams {
                break;
            }
        }
        self.finalize()
    }

    /// Применяет команду под защитой от паники: паника — конец сцены, а не падение рекордера.
    fn apply_guarded(&mut self, command: WriterCommand) {
        if catch_unwind(AssertUnwindSafe(|| self.apply(command))).is_err() {
            tracing::error!("рекордер сцены: паника в стадии записи, сцена кончается ошибкой записи");
            self.stop_writing(SceneEnding::WriteFailed {
                message: "паника в стадии записи".to_owned(),
            });
        }
    }

    /// Применяет команду и записывает, сколько она заняла: кадры меряет сама запись кадра (там своя разбивка), звук и
    /// прочее управление — здесь. Закрытие потока кадров не работа и не считается.
    fn apply(&mut self, command: WriterCommand) {
        let phase = match &command {
            WriterCommand::Frame(_) | WriterCommand::StreamClosed(_) => None,
            WriterCommand::Audio(_) => Some(WriterPhase::AudioItem),
            WriterCommand::ChangeStream(_)
            | WriterCommand::MemoryReset(_)
            | WriterCommand::MemoryKept(_)
            | WriterCommand::Pause { .. }
            | WriterCommand::Resume { .. } => Some(WriterPhase::ControlCommand),
        };
        let started = Instant::now();
        self.dispatch(command);
        if let Some(phase) = phase {
            self.timings.record(phase, started.elapsed());
        }
    }

    fn dispatch(&mut self, command: WriterCommand) {
        match command {
            WriterCommand::Frame(command) => {
                let FrameCommand { stream, header, frame } = *command;
                self.apply_frame(stream, header, frame);
            }
            WriterCommand::ChangeStream(change) => self.apply_stream_change(*change),
            WriterCommand::Audio(item) => self.apply_audio(item),
            WriterCommand::MemoryReset(reset) => {
                let recorded = self.writer.record_memory_reset(reset);
                self.note_memory_row(recorded);
            }
            WriterCommand::MemoryKept(kept) => {
                let recorded = self.writer.record_memory_kept(kept);
                self.note_memory_row(recorded);
            }
            WriterCommand::Pause { at } => self.apply_pause(at),
            WriterCommand::Resume { at } => self.apply_resume(at),
            WriterCommand::StreamClosed(stream) => {
                self.closed_streams.insert(stream);
            }
        }
    }

    // --- Кадры ----------------------------------------------------------------------------------------

    fn apply_frame(&mut self, stream: SceneStream, header: SceneFrameHeader, frame: PreparedFrame) {
        self.status.note_frame_taken_by_writer();
        if self.stopped_writing {
            self.recycle_cell(stream, frame);
            return;
        }
        if self.paused {
            self.status.count(CountedEvent::FrameDroppedWhilePaused);
            self.recycle_cell(stream, frame);
            return;
        }
        let record_bytes = frame.cell.capacity_bytes();
        // Часы приёмника обнуляются перед кадром: время вне записи кадров (прошлая смена сегмента, сброс) к нему
        // не относится.
        self.storage_clock.take();
        let started = Instant::now();
        let outcome = match frame.raw_result() {
            Some(raw_result) => self
                .writer
                .write_staged_frame_with_raw_result(stream, header, &frame.cell, raw_result),
            None => {
                self.status.count(CountedEvent::FrameWithoutFullResult);
                self.writer.write_staged_frame(stream, header, &frame.cell)
            }
        };
        self.timings
            .record_frame_call(started.elapsed(), self.storage_clock.take());
        self.recycle_cell(stream, frame);
        match outcome {
            Ok(SceneFrameOutcome::Written(_)) => self.after_frame_written(stream, header, record_bytes),
            Ok(SceneFrameOutcome::SceneFull) => self.stop_writing(SceneEnding::SizeLimit),
            Err(error) => self.stop_writing(ending_for_write_error(&error)),
        }
    }

    /// Кадр лёг в сцену: счётчики, начало чтения датчиков, конец разгона.
    fn after_frame_written(&mut self, stream: SceneStream, header: SceneFrameHeader, record_bytes: u64) {
        let frame = header.frame;
        let used_bytes = self.writer.capacity().used_bytes;
        self.status
            .note_frame_written(stream, record_bytes, used_bytes, frame.sensor_timestamp);
        if stream != SceneStream::Main {
            return;
        }
        self.last_main_sequence = Some(frame.sequence.0);
        let first = *self.first_main_timestamp.get_or_insert(frame.sensor_timestamp);
        if !self.sensors_started {
            self.start_sensors(first);
        }
        let warm_up_is_over = frame
            .sensor_timestamp
            .duration_since(first)
            .is_some_and(|spent| spent >= self.warm_up);
        if warm_up_is_over && !self.warm_up_end_marked {
            self.mark_warm_up_end(SceneFrameRef {
                stream,
                sequence: frame.sequence,
                sensor_timestamp: frame.sensor_timestamp,
            });
        }
    }

    /// Датчики читаются с запасом ДО первого кадра сцены: прошлое нужно оценке смаза и стабилизатору.
    fn start_sensors(&mut self, first_frame: SensorTimestamp) {
        self.sensors_started = true;
        let from = BoottimeNanos::from_nanos(first_frame.as_nanos()).saturating_sub(self.sensor_lead);
        for lane in &mut self.sensor_lanes {
            lane.start_reading(from);
        }
    }

    fn mark_warm_up_end(&mut self, frame: SceneFrameRef) {
        self.warm_up_end_marked = true;
        match self.writer.mark_warm_up_end(frame) {
            Ok(()) => {
                self.status.note_warm_up_end(frame);
                self.journal.emit_base(|| {
                    BaseRecord::Event(EventRecord::scene_warm_up_ended(
                        frame.sequence.0,
                        frame.sensor_timestamp.as_nanos(),
                    ))
                });
            }
            // Кадр только что записан, отказ — нарушение инварианта: молча сцена осталась бы «без полезной части».
            Err(error) => self.stop_writing(ending_for_write_error(&error)),
        }
    }

    fn recycle_cell(&self, stream: SceneStream, frame: PreparedFrame) {
        let Some(return_to) = self.recycle.get(&stream) else {
            return;
        };
        if return_to.send(frame).is_err() {
            // Поток кадров уже закончил и пула нет: ячейка просто освобождается.
            tracing::debug!(%stream, "рекордер сцены: пул ячеек закрыт, ячейка освобождена");
        }
    }

    // --- Смена потока, пауза, звук, память --------------------------------------------------------------

    fn apply_stream_change(&mut self, change: StreamChange) {
        let StreamChange {
            stream,
            source,
            cause,
            unrecorded,
            description,
            reply,
        } = change;
        if self.stopped_writing {
            Self::answer_change(&reply, Err("запись сцены уже остановлена".to_owned()));
            return;
        }
        let switched = match unrecorded {
            Some(unrecorded) => self
                .writer
                .change_stream_after_unrecorded_frames(stream, source, cause, unrecorded),
            None => self.writer.change_stream(stream, source, cause),
        };
        let changed = switched
            .and_then(|()| self.store_new_camera(description))
            .and_then(|()| self.writer.frame_stager(stream));
        match changed {
            Ok(stager) => {
                self.status.count(CountedEvent::StreamChange);
                Self::answer_change(&reply, Ok(stager));
            }
            Err(error) => {
                Self::answer_change(&reply, Err(error.to_string()));
                self.stop_writing(ending_for_write_error(&error));
            }
        }
    }

    /// Описание камеры нового потока. Отказ принять описание (имя, повтор) сцену не кончает: сцена без описания
    /// годна, а ошибка накопителя уйдёт наверх.
    fn store_new_camera(
        &mut self,
        description: Option<crate::writer_commands::CameraDescription>,
    ) -> Result<(), SceneWriteError> {
        let Some(description) = description else {
            return Ok(());
        };
        match self
            .writer
            .store_camera_description(&description.camera, &description.bytes)
        {
            Ok(()) => Ok(()),
            Err(SceneWriteError::CameraDescriptionAlreadyStored { .. }) => Ok(()),
            Err(error) if is_storage_failure(&error) => Err(error),
            Err(error) => {
                tracing::error!(camera = description.camera, %error, "рекордер сцены: описание камеры не записано");
                Ok(())
            }
        }
    }

    fn answer_change(
        reply: &std::sync::mpsc::SyncSender<Result<FrameStager, String>>,
        answer: Result<FrameStager, String>,
    ) {
        if reply.send(answer).is_err() {
            tracing::warn!("рекордер сцены: поток кадров не дождался ответа о смене потока");
        }
    }

    fn apply_pause(&mut self, at: BoottimeNanos) {
        if self.stopped_writing {
            return;
        }
        match self.writer.pause(at) {
            Ok(()) => self.paused = true,
            Err(error) => self.stop_writing(ending_for_write_error(&error)),
        }
    }

    fn apply_resume(&mut self, at: BoottimeNanos) {
        if self.stopped_writing {
            return;
        }
        match self.writer.resume(at) {
            Ok(()) => self.paused = false,
            Err(error) => self.stop_writing(ending_for_write_error(&error)),
        }
    }

    fn note_memory_row(&self, recorded: Result<(), SceneWriteError>) {
        if let Err(error) = recorded {
            self.status.count(CountedEvent::MemoryRowRejected);
            tracing::error!(%error, "рекордер сцены: строка описи памяти отвергнута");
        }
    }

    fn apply_audio(&mut self, item: AudioItem) {
        if !self.stopped_writing {
            let recorded = match item {
                AudioItem::Opened(format) => self.writer.open_audio(format),
                AudioItem::Block { header, bytes } => self.writer.append_audio(header, &bytes),
                AudioItem::Gap(gap) => self.writer.record_audio_gap(gap),
            };
            match recorded {
                Ok(()) => {}
                Err(error) if is_storage_failure(&error) => self.stop_writing(ending_for_write_error(&error)),
                Err(error) => {
                    self.status.count(CountedEvent::AudioItemRejected);
                    tracing::error!(%error, "рекордер сцены: элемент звука отвергнут");
                }
            }
        }
        AudioSender::note_processed(&self.audio_queued_items);
    }

    // --- Датчики и конец ------------------------------------------------------------------------------

    fn poll_sensors(&mut self) {
        if self.stopped_writing {
            return;
        }
        let round_started = Instant::now();
        let outcome = self.pump_sensor_lanes();
        self.timings.record(WriterPhase::SensorRound, round_started.elapsed());
        if let Err(error) = outcome {
            let ending = ending_for_write_error(&error);
            self.stop_writing(ending);
        }
    }

    /// Один круг по дорожкам датчиков. `Err` — отказ накопителя: круг прерывается.
    fn pump_sensor_lanes(&mut self) -> Result<(), SceneWriteError> {
        for lane in &mut self.sensor_lanes {
            match lane.pump(&mut self.writer) {
                Ok(report) if report.rejected_samples > 0 => self
                    .status
                    .count(CountedEvent::SensorSampleRejected(report.rejected_samples)),
                Ok(_) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Накопитель отказал или предел объёма достигнут: назначаем конец и перестаём писать.
    fn stop_writing(&mut self, ending: SceneEnding) {
        self.stopped_writing = true;
        self.latch.decide(ending);
    }

    /// Последний круг датчиков, событие конца в журнал, сводка времени. Писатель уходит наружу.
    fn finalize(mut self) -> WriterExit {
        self.poll_sensors();
        let ending = self.latch.ending();
        if let Some(ending) = &ending {
            let last_sequence = self.last_main_sequence;
            self.journal
                .emit_base(|| BaseRecord::Event(EventRecord::scene_ended(journal_reason(ending), last_sequence)));
        }
        // Дорожки ещё живы: подписки датчиков отдают свой счёт до уничтожения.
        let sensors = self.sensor_lanes.iter().map(SensorLane::outcome).collect();
        let costs = self.timings.into_costs();
        log_writer_costs(&costs);
        WriterExit {
            writer: self.writer,
            report: WriterReport { costs, sensors },
        }
    }
}

/// Ошибка писателя → конец сцены: нехватка места названа отдельно, остальное — сбой записи.
pub(crate) fn ending_for_write_error(error: &SceneWriteError) -> SceneEnding {
    if error.is_out_of_space() {
        SceneEnding::OutOfSpace
    } else {
        SceneEnding::WriteFailed {
            message: error.to_string(),
        }
    }
}
