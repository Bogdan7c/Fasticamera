//! Цикл потока записи и его запуск/остановка.

use std::fs::{self, File};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use super::command::{BeginRequest, Command, EndRequest};
use super::prehistory::Prehistory;
use super::queues::WriterQueues;
use super::session::RecordingSession;
use crate::clock::boottime_ns;
use crate::config::JournalConfig;
use crate::directory::JournalDirectory;
use crate::outcome::JournalFailure;
use crate::record::{JournalOwnEvent, LossLane, QueuedRecord, StampedRecord};
use crate::sink::SinkShared;

/// Имя потока записи (Linux обрезает имена до 15 байт, в `/proc` оно видно как `fasticamera-jou`).
const WRITER_THREAD_NAME: &str = "fasticamera-journal";

/// Место, где лежат получатели очередей, пока поток не запущен: поток забирает их при старте и возвращает при
/// выходе. Если запустить поток не удалось, получатели остаются тут и следующая попытка их найдёт.
pub(crate) type QueueSlot = Arc<Mutex<Option<WriterQueues>>>;

/// Рукоятка живого потока записи.
pub(crate) struct WriterHandle {
    control: Sender<Command>,
    join: JoinHandle<()>,
}

impl WriterHandle {
    /// Отправляет команду. Поток уже остановился — `WriterUnavailable`.
    pub(crate) fn send(&self, command: Command) -> Result<(), JournalFailure> {
        self.control
            .send(command)
            .map_err(|_| JournalFailure::WriterUnavailable)
    }

    /// Останавливает поток и дожидается его: после возврата получатель очереди снова лежит в [`QueueSlot`].
    pub(crate) fn stop(self) {
        // Ошибка отправки значит, что поток уже вышел сам; join ниже всё равно корректен.
        let _ = self.control.send(Command::Shutdown);
        if self.join.join().is_err() {
            tracing::error!("frame-journal: writer thread panicked");
        }
    }
}

/// Запускает поток записи.
pub(crate) fn spawn_writer(
    config: JournalConfig,
    directory: JournalDirectory,
    shared: Arc<SinkShared>,
    queue_slot: QueueSlot,
) -> std::io::Result<WriterHandle> {
    let (control, control_receiver) = mpsc::channel();
    let join = std::thread::Builder::new()
        .name(WRITER_THREAD_NAME.to_owned())
        .spawn(move || {
            let queues = queue_slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some(queues) = queues else {
                tracing::error!("frame-journal: record queues are missing, writer exits");
                return;
            };
            let prehistory = Prehistory::new(config.prehistory_ns(), config.prehistory_max_records);
            let worker = WriterThread {
                config,
                directory,
                shared,
                queues,
                control: control_receiver,
                prehistory,
                session: None,
                flush_requested: false,
            };
            let queues = worker.run();
            *queue_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(queues);
        })?;
    Ok(WriterHandle { control, join })
}

struct WriterThread {
    config: JournalConfig,
    directory: JournalDirectory,
    shared: Arc<SinkShared>,
    queues: WriterQueues,
    control: Receiver<Command>,
    prehistory: Prehistory,
    session: Option<RecordingSession<File>>,
    /// Была паника: сбросить файл в ближайший такт, не дожидаясь периода сброса.
    flush_requested: bool,
}

impl WriterThread {
    /// Главный цикл. Возвращает получатели очередей для следующего запуска.
    fn run(mut self) -> WriterQueues {
        loop {
            match self.control.recv_timeout(self.config.drain_interval()) {
                Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    self.drain_queue();
                    if let Some(session) = self.session.take() {
                        session.close_without_footer();
                    }
                    break;
                }
                Ok(command) => {
                    self.drain_queue();
                    self.execute(command);
                }
                Err(RecvTimeoutError::Timeout) => self.drain_queue(),
            }
            self.flush_if_due();
        }
        self.queues
    }

    fn execute(&mut self, command: Command) {
        match command {
            Command::Begin(request) => self.begin_recording(*request),
            Command::End(request) => self.end_recording(request),
            Command::Shutdown => {}
        }
    }

    /// Вычерпывает все очереди (основную, полосу сводок, полосы слоя `stabilization`, `processing` и `three_a`; не
    /// больше их ёмкости за раз, чтобы нагруженный продюсер не запер цикл) и учитывает потери приёмника по каждой полосе.
    fn drain_queue(&mut self) {
        let now_ns = boottime_ns();
        for stamped in self.queues.drain_in_time_order(&self.config) {
            self.route(stamped, now_ns);
        }
        let lost = self.shared.take_lost();
        if lost > 0 {
            self.route_loss(lost, LossLane::Base, now_ns);
        }
        let lost_summaries = self.shared.take_lost_summaries();
        if lost_summaries > 0 {
            self.route_loss(lost_summaries, LossLane::Summary, now_ns);
        }
        let lost_stabilization = self.shared.take_lost_stabilization();
        if lost_stabilization > 0 {
            self.route_loss(lost_stabilization, LossLane::Stabilization, now_ns);
        }
        let lost_processing = self.shared.take_lost_processing();
        if lost_processing > 0 {
            self.route_loss(lost_processing, LossLane::Processing, now_ns);
        }
        let lost_three_a = self.shared.take_lost_three_a();
        if lost_three_a > 0 {
            self.route_loss(lost_three_a, LossLane::ThreeA, now_ns);
        }
        if self.session.is_none() {
            self.prehistory.trim_by_age(now_ns);
        }
    }

    /// Запись идёт в файл, если запись видео идёт, иначе — в предысторию.
    fn route(&mut self, stamped: StampedRecord, now_ns: u64) {
        match self.session.as_mut() {
            Some(session) => {
                self.flush_requested |= stamped.record.is_panic();
                session.accept(&stamped);
            }
            None => self.prehistory.push(stamped, now_ns),
        }
    }

    /// Потеря на входе очереди или полосы видна в журнале событием `journal_records_lost` (инвариант 3).
    fn route_loss(&mut self, count: u64, lane: LossLane, now_ns: u64) {
        match self.session.as_mut() {
            Some(session) => session.report_lost(count, lane, now_ns),
            None => {
                let event = QueuedRecord::journal_event(JournalOwnEvent::JournalRecordsLost { count, lane });
                self.prehistory.push(
                    StampedRecord {
                        timestamp_ns: now_ns,
                        record: event,
                    },
                    now_ns,
                );
            }
        }
    }

    fn begin_recording(&mut self, request: BeginRequest) {
        self.prehistory.trim_by_age(request.started_ns);
        let (records, lost_by_limit) = self.prehistory.take_all();
        match self.open_session(&request, records) {
            Ok(mut session) => {
                if lost_by_limit > 0 {
                    session.report_lost(lost_by_limit, LossLane::Base, boottime_ns());
                }
                let path = session.path().to_owned();
                if request.reply.send(Ok(path.clone())).is_ok() {
                    self.session = Some(session);
                } else {
                    // Вызывающий уже не ждёт (вышел срок): записи не будет, пустой файл убираем.
                    tracing::warn!(path = %path.display(), "frame-journal: begin_recording timed out, journal discarded");
                    session.close_without_footer();
                    remove_file_logged(&path);
                }
            }
            Err(failure) => {
                // Ответ мог не дойти (срок вышел): тогда сбой всё равно виден в логе.
                if request.reply.send(Err(failure)).is_err() {
                    tracing::warn!(
                        ?failure,
                        "frame-journal: begin_recording failed after the caller stopped waiting"
                    );
                }
            }
        }
    }

    fn open_session(
        &self,
        request: &BeginRequest,
        records: Vec<StampedRecord>,
    ) -> Result<RecordingSession<File>, JournalFailure> {
        let (file, path) = self
            .directory
            .claim_journal_file(&request.start.video.file_name)
            .inspect_err(|failure| {
                tracing::warn!(?failure, "frame-journal: cannot create journal file");
            })?;
        RecordingSession::start(file, path.clone(), request, &self.config, records)
            .inspect_err(|_| remove_file_logged(&path))
    }

    fn end_recording(&mut self, request: EndRequest) {
        let result = match self.session.take() {
            Some(session) => Ok(session.finish(request.ended_ns)),
            None => Err(JournalFailure::WriterUnavailable),
        };
        if request.reply.send(result).is_err() {
            tracing::warn!("frame-journal: end_recording finished after the caller stopped waiting");
        }
    }

    /// Сброс на диск не реже периода из конфига; паника сбрасывается в ближайший такт.
    fn flush_if_due(&mut self) {
        let flush_requested = std::mem::take(&mut self.flush_requested);
        let flush_interval = self.config.flush_interval();
        if let Some(session) = self.session.as_mut() {
            if flush_requested {
                session.flush_now();
            } else {
                session.flush_if_due(flush_interval);
            }
        }
    }
}

fn remove_file_logged(path: &std::path::Path) {
    if let Err(error) = fs::remove_file(path) {
        tracing::warn!(path = %path.display(), %error, "frame-journal: cannot remove discarded journal file");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::layer::{LayerSet, WarpGridDetail};
    use crate::recording::{AppInfo, DeviceInfo, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo};
    use crate::summary::JournalSummaryGrid;
    use crate::test_support::TempDir;

    fn worker_in(directory: &std::path::Path) -> WriterThread {
        let config = JournalConfig::default();
        let (_record_sender, records) = mpsc::sync_channel(4);
        let (_summary_sender, summaries) = mpsc::sync_channel(4);
        let (_stabilization_sender, stabilization) = mpsc::sync_channel(4);
        let (_processing_sender, processing) = mpsc::sync_channel(4);
        let (_three_a_sender, three_a) = mpsc::sync_channel(4);
        let (_control_sender, control) = mpsc::channel();
        WriterThread {
            prehistory: Prehistory::new(config.prehistory_ns(), config.prehistory_max_records),
            config,
            directory: JournalDirectory::new(directory),
            shared: Arc::new(SinkShared::new()),
            queues: WriterQueues {
                records,
                summaries,
                stabilization,
                processing,
                three_a,
            },
            control,
            session: None,
            flush_requested: false,
        }
    }

    /// Вызывающий не дождался ответа (срок вышел): поток не оставляет «бесхозный» открытый журнал.
    #[test]
    fn begin_after_the_caller_gave_up_discards_the_file() {
        let temp = TempDir::new("late-begin");
        let mut worker = worker_in(temp.path());
        let (reply, answer) = mpsc::sync_channel(1);
        drop(answer);
        let request = BeginRequest {
            start: RecordingJournalStart {
                app: AppInfo {
                    version: "1".to_owned(),
                    build_type: "debug".to_owned(),
                },
                device: DeviceInfo { model: "m".to_owned() },
                mode: RecordingMode::Video,
                video: VideoInfo {
                    file_name: "late.mov".to_owned(),
                    container: "mov".to_owned(),
                    muxer_backend: "rust_mov".to_owned(),
                    width: 1,
                    height: 1,
                    fps: 30.0,
                    codec: "hevc".to_owned(),
                    dynamic_range: "sdr".to_owned(),
                    stabilization: "off".to_owned(),
                },
                settings: SettingsSnapshot::new(),
                thermal_at_start: None,
                power_at_start: None,
                performance_hint: None,
            },
            layers: LayerSet::empty(),
            summary_grid: JournalSummaryGrid::DEFAULT,
            warp_grid: WarpGridDetail::SummaryOnly,
            started_ns: boottime_ns(),
            started_unix_ms: None,
            reply,
        };

        worker.begin_recording(request);

        assert!(worker.session.is_none(), "записи нет");
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0, "файл убран");
    }
}
