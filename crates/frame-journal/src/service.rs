//! Владелец жизни журнала: включает и выключает его, держит поток записи, открывает и закрывает файл записи.
//!
//! Методы зовут управляющие потоки приложения (настройки, сценарий записи), НЕ поток отрисовки и не поток
//! камеры: они берут замок службы и могут ждать ответа потока записи (до `command_timeout_ms`).
//! Продюсеры замка службы не видят: им хватает [`crate::JournalSink`].
//!
//! Состояние службы — одно, под одним замком, поэтому «включить», «начать запись» и «очистить» не гоняются
//! друг с другом.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::clock::JournalClock;
use crate::config::{ConfigError, JournalConfig};
use crate::directory::JournalDirectory;
use crate::layer::{JournalDesired, WarpGridDetail};
use crate::outcome::{BeginOutcome, ClearOutcome, EndOutcome, JournalFailure};
use crate::record::{JournalOwnEvent, QueuedRecord};
use crate::recording::{
    JournalStartDetails, RecordingJournalEnd, RecordingJournalStart, SceneJournalStart, SimulatorRun,
};
use crate::sink::{JournalSink, SinkLanes, SinkShared};
use crate::summary::{JournalSummaryGrid, SummaryGridSide};
use crate::writer::{BeginRequest, Command, EndRequest, QueueSlot, WriterHandle, WriterQueues, spawn_writer};

#[path = "service_run.rs"]
mod run;

/// Служба журнала.
pub struct JournalService {
    config: JournalConfig,
    directory: JournalDirectory,
    shared: Arc<SinkShared>,
    /// Ревизия сборки приложения для заголовка журнала (`header.app.revision`); задаётся при создании службы.
    build_revision: Option<String>,
    /// Прогон симулятора (`header.simulator`); на телефоне нет. Как и ревизия, задаётся при создании службы.
    simulator: Option<SimulatorRun>,
    /// Получатель очереди: лежит здесь, пока поток записи не запущен.
    queue_slot: QueueSlot,
    state: Mutex<ServiceState>,
}

/// Изменяемое состояние службы.
struct ServiceState {
    /// Что сейчас действует (приёмники видят именно это).
    applied: JournalDesired,
    /// Желание, пришедшее во время записи: действует со следующей записи (E14).
    deferred: Option<JournalDesired>,
    /// Файл текущей записи, если она идёт.
    recording_path: Option<PathBuf>,
    /// Живой поток записи; есть, пока журнал включён.
    writer: Option<WriterHandle>,
    /// Прогон на ПК, держащий журнал по своему пути (`sim-10`); на телефоне не бывает.
    run: Option<run::RunHold>,
}

impl JournalService {
    /// Создаёт службу. Журнал выключен: потока, очереди и файлов нет, пока не придёт [`Self::set_desired`].
    ///
    /// Конфиг проверяется здесь: неверное значение — ошибка с именем поля, а не молчаливая подгонка.
    pub fn new(config: JournalConfig, directory: JournalDirectory) -> Result<Self, ConfigError> {
        config.validate()?;
        Ok(Self {
            config,
            directory,
            shared: Arc::new(SinkShared::new()),
            build_revision: None,
            simulator: None,
            queue_slot: Arc::new(Mutex::new(None)),
            state: Mutex::new(ServiceState {
                applied: JournalDesired::disabled(),
                deferred: None,
                recording_path: None,
                writer: None,
                run: None,
            }),
        })
    }

    /// Задаёт ревизию сборки приложения: она попадает в заголовок каждого файла журнала (`header.app.revision`), и по
    /// ней видно, каким кодом снят журнал. Не вызвана — поле в заголовке не пишется. Это свойство процесса, а не записи,
    /// поэтому оно задаётся службе один раз, а не каждому старту записи.
    #[must_use]
    pub fn with_build_revision(mut self, revision: impl Into<String>) -> Self {
        self.build_revision = Some(revision.into());
        self
    }

    /// Помечает все файлы журнала этой службы прогоном симулятора (`header.simulator`). Не вызвана — поля в
    /// заголовке нет и заголовок тот же, что на телефоне.
    #[must_use]
    pub fn with_simulator_run(mut self, run: SimulatorRun) -> Self {
        self.simulator = Some(run);
        self
    }

    /// Задаёт часы меток: все `t` записей (включая события самого журнала), `started_ns` заголовка, возраст
    /// предыстории и конец записи [`RecordingJournalEnd::now`]. Не вызвана — настоящие часы `CLOCK_BOOTTIME`.
    ///
    /// Настоящими остаются темп потока записи (вычерпывание, сброс на диск), срок ответа на команду и настенная дата
    /// `started_unix_ms`. Часы действуют и на приёмники, розданные до вызова.
    #[must_use]
    pub fn with_clock(self, clock: Arc<dyn JournalClock>) -> Self {
        self.shared.set_clock(clock);
        self
    }

    /// Отправитель записи на полной очереди ждёт места, а не теряет её (пошаговый прогон на ПК, `sim-10`: журнал не
    /// должен зависеть от того, успел ли поток записи). Приложение на телефоне этого не включает.
    #[must_use]
    pub fn with_producers_waiting_for_room(self) -> Self {
        self.shared.make_producers_wait_for_room();
        self
    }

    /// Приёмник для систем. Можно раздать до включения журнала: он оживёт, когда журнал включат.
    pub fn sink(&self) -> JournalSink {
        JournalSink::connected(Arc::clone(&self.shared))
    }

    /// Задаёт желаемое состояние (общий тумблер, слои и сетка зон сводок). Вне записи действует сразу; во время
    /// записи — со следующей (набор слоёв и сетка фиксируются на старте записи и стоят в заголовке, E14).
    pub fn set_desired(&self, desired: JournalDesired) {
        let mut state = self.lock_state();
        if let Some(run) = &mut state.run {
            run.restore = desired;
        } else if state.recording_path.is_some() {
            state.deferred = Some(desired);
        } else {
            self.apply(&mut state, desired);
        }
    }

    /// Начинает журнал записи видео: открывает файл, пишет заголовок и предысторию. Исход возвращается
    /// синхронно; запись видео от него не зависит (сбой журнала не роняет камеру).
    pub fn begin_recording(&self, start: RecordingJournalStart) -> BeginOutcome {
        self.begin(start.into())
    }

    /// Начинает журнал записи сцены (sim-04): тот же путь, что у видео (заголовок, предыстория, итог), но без
    /// видеофайла: файл `<номер сцены>.journal.jsonl` создаётся в каталоге сцены (E85) и очистке журналов не виден.
    /// Исходы те же; отдельно: каталога сцены нет или файл с таким именем уже есть — `Failed(Io { stage: CreateFile, .. })`.
    pub fn begin_scene_recording(&self, start: SceneJournalStart) -> BeginOutcome {
        self.begin(start.into())
    }

    /// Общий старт записи любого вида. Вид и место файла уже решены в `start`.
    fn begin(&self, start: JournalStartDetails) -> BeginOutcome {
        self.begin_locked(&mut self.lock_state(), start)
    }

    /// Старт под уже взятым замком службы.
    fn begin_locked(&self, state: &mut ServiceState, mut start: JournalStartDetails) -> BeginOutcome {
        if state.recording_path.is_some() {
            return BeginOutcome::AlreadyRecording;
        }
        if !state.applied.enabled {
            return BeginOutcome::Off;
        }
        let Some(writer) = state.writer.as_ref() else {
            return BeginOutcome::Failed(JournalFailure::WriterUnavailable);
        };

        // Прогон обещал своё место записи видео: её журнал ложится туда.
        let run_placement = state.run.as_ref().and_then(|run| run.placement_for(&start.subject));
        let takes_run_place = run_placement.is_some();
        if let Some(placement) = run_placement {
            start.placement = placement;
        }
        let (reply, answer) = mpsc::sync_channel(1);
        let request = BeginRequest {
            start,
            build_revision: self.build_revision.clone(),
            simulator: self.simulator.clone(),
            layers: state.applied.layers,
            summary_grid: state.applied.summary_grid,
            warp_grid: state.applied.warp_grid,
            started_ns: self.shared.now_ns(),
            started_unix_ms: unix_now_ms(),
            reply,
        };
        if let Err(failure) = writer.send(Command::Begin(Box::new(request))) {
            return BeginOutcome::Failed(failure);
        }
        match wait_for_answer(&answer, &self.config) {
            Ok(path) => {
                state.recording_path = Some(path.clone());
                // Номер файла растёт ТОЛЬКО после того, как поток записи отрезал предысторию и открыл файл: продюсер,
                // заметивший новый номер, отдаёт записи, которые встанут в очередь позже среза и попадут в этот файл.
                self.shared.note_file_started();
                if takes_run_place && let Some(run) = &mut state.run {
                    run.note_video_opened();
                }
                BeginOutcome::Started { path }
            }
            Err(failure) => {
                tracing::warn!(
                    ?failure,
                    "frame-journal: begin_recording failed, recording continues without a journal"
                );
                BeginOutcome::Failed(failure)
            }
        }
    }

    /// Заканчивает журнал записи: поток дочерпывает очередь, пишет итог и закрывает файл.
    pub fn end_recording(&self, end: RecordingJournalEnd) -> EndOutcome {
        // Момент конца фиксируется до замка: ожидание замка не должно удлинять запись.
        let ended_ns = end.resolve(|| self.shared.now_ns());
        let mut state = self.lock_state();
        // Файл, открытый самим прогоном, закрывает только `close_run_journal`.
        if state.recording_path.is_none() || state.run.as_ref().is_some_and(run::RunHold::owns_open_file) {
            return EndOutcome::NotRecording;
        }
        let outcome = self.finish_recording(&state, ended_ns);
        if let Some(run) = &mut state.run {
            run.note_video_finished(&outcome);
        }
        // Что бы ни ответил поток, запись для службы закончена; отложенное желание вступает в силу.
        state.recording_path = None;
        if let Some(deferred) = state.deferred.take() {
            self.apply(&mut state, deferred);
        }
        outcome
    }

    /// Удаляет закрытые журналы. Журнал, который пишется сейчас, не трогает (FR19). Работает и при
    /// выключенном журнале: потока для этого не нужно.
    pub fn clear_journals(&self) -> ClearOutcome {
        let state = self.lock_state();
        self.directory.clear_closed(state.recording_path.as_deref())
    }

    /// Паника в потоке приложения: событие `panic` в очередь (только `try_send`), файл пишет поток записи
    /// и сбрасывает его на диск в ближайший такт.
    pub fn note_panic(&self, thread_name: &str, message: &str) {
        if !self.shared.is_active() {
            return;
        }
        let event = JournalOwnEvent::Panic {
            thread: thread_name.to_owned(),
            message: message.to_owned(),
        };
        self.shared.push(QueuedRecord::journal_event(event));
    }

    fn finish_recording(&self, state: &ServiceState, ended_ns: u64) -> EndOutcome {
        let Some(writer) = state.writer.as_ref() else {
            return EndOutcome::Failed(JournalFailure::WriterUnavailable);
        };
        let (reply, answer) = mpsc::sync_channel(1);
        if let Err(failure) = writer.send(Command::End(EndRequest { ended_ns, reply })) {
            return EndOutcome::Failed(failure);
        }
        match wait_for_answer(&answer, &self.config) {
            Ok(summary) => EndOutcome::Finished(summary),
            Err(failure) => {
                tracing::warn!(?failure, "frame-journal: end_recording was not confirmed");
                EndOutcome::Failed(failure)
            }
        }
    }

    /// Применяет желаемое состояние: поднимает или останавливает поток, публикует флаги приёмникам.
    fn apply(&self, state: &mut ServiceState, desired: JournalDesired) {
        if desired.enabled {
            self.ensure_writer(state);
            // Флаги включаем только при живом потоке: иначе записи копились бы в очереди без читателя.
            let writer_alive = state.writer.is_some();
            let applied = if writer_alive {
                self.within_config_limits(desired)
            } else {
                JournalDesired::disabled()
            };
            self.shared
                .publish_state(applied.enabled, applied.layers, applied.summary_grid, applied.warp_grid);
            state.applied = applied;
        } else {
            // Сначала выключаем приёмники, потом останавливаем поток: он дочерпывает остаток очередей.
            let applied = self.within_config_limits(desired);
            self.shared
                .publish_state(false, applied.layers, applied.summary_grid, applied.warp_grid);
            if let Some(writer) = state.writer.take() {
                writer.stop();
            }
            state.applied = applied;
        }
    }

    /// Желание, приведённое к пределам конфига: сетка зон не крупнее `summary_grid_max_side`. Урезание не
    /// молчаливое: оно попадает в лог, а действующая сетка видна в заголовке записи.
    fn within_config_limits(&self, desired: JournalDesired) -> JournalDesired {
        // Конфиг проверен при создании службы, поэтому сторона в пределах; запасной вариант — жёсткий предел.
        let limit = SummaryGridSide::new(self.config.summary_grid_max_side).unwrap_or(SummaryGridSide::MAX);
        let grid = desired.summary_grid.limited_to(limit);
        if grid != desired.summary_grid {
            tracing::warn!(
                requested = ?desired.summary_grid,
                applied = ?grid,
                "frame-journal: summary grid is larger than summary_grid_max_side, clipped"
            );
        }
        desired.with_summary_grid(grid)
    }

    /// Создаёт очередь и полосы (при первом включении) и запускает поток записи, если его ещё нет.
    fn ensure_writer(&self, state: &mut ServiceState) {
        if state.writer.is_some() {
            return;
        }
        if !self.shared.has_lanes() {
            let (records_sender, records) = mpsc::sync_channel(self.config.queue_capacity);
            let (summaries_sender, summaries) = mpsc::sync_channel(self.config.summary_queue_capacity);
            let (stabilization_sender, stabilization) = mpsc::sync_channel(self.config.stabilization_queue_capacity);
            let (processing_sender, processing) = mpsc::sync_channel(self.config.processing_queue_capacity);
            let (three_a_sender, three_a) = mpsc::sync_channel(self.config.three_a_queue_capacity);
            self.shared.install_lanes(SinkLanes {
                records: records_sender,
                summaries: summaries_sender,
                stabilization: stabilization_sender,
                processing: processing_sender,
                three_a: three_a_sender,
            });
            *self.queue_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(WriterQueues {
                records,
                summaries,
                stabilization,
                processing,
                three_a,
            });
        }
        match spawn_writer(
            self.config.clone(),
            self.directory.clone(),
            Arc::clone(&self.shared),
            Arc::clone(&self.queue_slot),
        ) {
            Ok(writer) => state.writer = Some(writer),
            Err(error) => tracing::error!(%error, "frame-journal: cannot start the writer thread, journal stays off"),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, ServiceState> {
        // Отравленный замок не повод ронять камеру: состояние службы остаётся согласованным (каждая операция
        // завершается до отпускания замка).
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for JournalService {
    /// Останавливает поток записи. Журнал открытой записи остаётся оборванным (без итога), как после гибели процесса.
    fn drop(&mut self) {
        self.shared.publish_state(
            false,
            crate::layer::LayerSet::empty(),
            JournalSummaryGrid::DEFAULT,
            WarpGridDetail::SummaryOnly,
        );
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(writer) = state.writer.take() {
            writer.stop();
        }
    }
}

/// Ждёт ответ потока записи не дольше срока из конфига.
fn wait_for_answer<T>(
    answer: &Receiver<Result<T, JournalFailure>>,
    config: &JournalConfig,
) -> Result<T, JournalFailure> {
    match answer.recv_timeout(config.command_timeout()) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(JournalFailure::Timeout),
        // Поток записи вышел, не ответив.
        Err(RecvTimeoutError::Disconnected) => Err(JournalFailure::WriterUnavailable),
    }
}

/// Настенное время, мс от 1970 года; `None`, если часы показывают время до 1970.
fn unix_now_ms() -> Option<u64> {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(since_epoch) => Some(since_epoch.as_millis() as u64),
        Err(error) => {
            tracing::warn!(%error, "frame-journal: wall clock is before 1970, started_unix_ms omitted");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn missing_answer_within_the_deadline_is_a_timeout() {
        let config = JournalConfig {
            command_timeout_ms: 5,
            ..JournalConfig::default()
        };
        let (_sender, answer) = mpsc::sync_channel::<Result<u32, JournalFailure>>(1);
        let started = std::time::Instant::now();
        assert_eq!(wait_for_answer(&answer, &config), Err(JournalFailure::Timeout));
        assert!(started.elapsed() >= Duration::from_millis(5));
    }

    #[test]
    fn answer_and_closed_channel_are_told_apart() {
        let config = JournalConfig::default();
        let (sender, answer) = mpsc::sync_channel::<Result<u32, JournalFailure>>(1);
        sender.send(Ok(7)).unwrap();
        assert_eq!(wait_for_answer(&answer, &config), Ok(7));
        drop(sender);
        assert_eq!(
            wait_for_answer(&answer, &config),
            Err(JournalFailure::WriterUnavailable)
        );
    }

    #[test]
    fn invalid_config_is_rejected_with_the_field_name() {
        let config = JournalConfig {
            queue_capacity: 0,
            ..JournalConfig::default()
        };
        let error = JournalService::new(config, JournalDirectory::new("/nonexistent"))
            .err()
            .unwrap();
        assert_eq!(error.field, "queue_capacity");
    }
}
