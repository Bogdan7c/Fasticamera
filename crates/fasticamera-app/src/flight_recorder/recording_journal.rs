//! Журнал одной записи видео: начало при нажатии «Запись», конец после закрытия файла (решение FR3).
//!
//! # Где живёт
//! У [`crate::video_recording::ProductVideoRecorder`]: именно он исполняет команды старта/паузы/стопа и владеет
//! моментами, в которые рождаются границы записи (`RecordBoundary`). Копия [`RecordingJournal`] есть и у порта
//! кодера (ему нужен флаг «писать пакеты в журнал», E14).
//!
//! # Потоки
//! `begin`/`end` зовутся СИНХРОННО на потоке, исполняющем команду записи (`fasticamera-video-control`): исход нужен
//! до открытия кодера, а конец записи обязан опередить следующее начало. Цена: `begin` открывает файл
//! (миллисекунды, при сбое диска — до `command_timeout_ms` службы, 2 с по умолчанию). Из потоков отрисовки и камеры
//! этот тип не вызывается: им хватает приёмника ([`frame_journal::JournalSink`]).
//!
//! # Инварианты
//! * Журнал только наблюдает: исход `begin` на решения записи не влияет (сбой журнала — только предупреждение).
//! * `end` закрывает ТОЛЬКО тот журнал, который открыл этот же рекордер: отказ второго старта не закрывает журнал
//!   идущей записи другого рекордера.
//! * Флаг [`RecordingJournal::packets_enabled`] фиксируется при открытии журнала записи и до `end` не меняется
//!   (E14): сессия записи файла получает его при открытии и не перечитывает.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use frame_journal::record::{ActionRecord, BaseRecord, EventRecord, MuxerBackend, ThermalLevel};
use frame_journal::{
    BeginOutcome, EndOutcome, JournalService, JournalSink, RecordingJournalEnd, RecordingJournalStart,
    SceneJournalStart,
};

use super::journal_time::JournalTime;
use super::mux_packets::MuxPacketJournal;
use super::recording_header::StartEnvironment;
use super::service_wiring::RecorderIdentity;
use super::start_environment::StartEnvironmentSource;

const LOG_TARGET: &str = "fasticamera::flight_recorder";

struct Target {
    service: Arc<JournalService>,
    sink: JournalSink,
    identity: RecorderIdentity,
    /// Откуда брать нагрев, питание и режим подсказки для заголовка; части подключаются корнем композиции позже
    /// журнала.
    environment: StartEnvironmentSource,
    /// Часы меток службы: ими же метится начало записи сэмпла в файл (`muxer_write`).
    time: JournalTime,
}

/// Журнал записи видео для одного рекордера. Клон делит состояние «журнал этой записи открыт».
#[derive(Clone)]
pub struct RecordingJournal {
    /// `None` — журнала нет (умолчание у рекордеров сценариев и тестов).
    target: Option<Arc<Target>>,
    /// Журнал записи этого рекордера открыт (служба ответила `Started`).
    started: Arc<AtomicBool>,
}

impl Default for RecordingJournal {
    fn default() -> Self {
        Self::off()
    }
}

impl RecordingJournal {
    /// Журнала нет: все вызовы — пустые.
    pub fn off() -> Self {
        Self {
            target: None,
            started: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn connected(
        service: Arc<JournalService>,
        sink: JournalSink,
        identity: RecorderIdentity,
        environment: StartEnvironmentSource,
        time: JournalTime,
    ) -> Self {
        Self {
            target: Some(Arc::new(Target {
                service,
                sink,
                identity,
                environment,
                time,
            })),
            started: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Открывает журнал записи. `make_start` собирает заголовок и зовётся, только если журнал включён
    /// (выключенному не нужны ни аллокации, ни разбор профиля). Исход возвращается как есть: `Off`, `Failed` и
    /// `AlreadyRecording` не сливаются, но запись видео от них не зависит.
    pub fn begin(&self, make_start: impl FnOnce(&RecorderIdentity) -> RecordingJournalStart) -> BeginOutcome {
        let Some(target) = &self.target else {
            return BeginOutcome::Off;
        };
        if !target.sink.is_base_active() {
            return BeginOutcome::Off;
        }
        if self.started.swap(false, Ordering::AcqRel) {
            // Прежняя запись этого рекордера не закрыла журнал (путь без `end`): закрываем её, чтобы не потерять итог.
            tracing::warn!(target: LOG_TARGET, "журнал прежней записи не был закрыт: закрываю перед новым");
            log_end(target.service.end_recording(RecordingJournalEnd::now()));
        }
        let outcome = target.service.begin_recording(make_start(&target.identity));
        match &outcome {
            BeginOutcome::Started { path } => {
                self.started.store(true, Ordering::Release);
                tracing::info!(target: LOG_TARGET, path = %path.display(), "журнал записи открыт");
            }
            BeginOutcome::Failed(failure) => {
                tracing::warn!(target: LOG_TARGET, %failure, "журнал записи не открылся: запись идёт без него");
            }
            BeginOutcome::Off | BeginOutcome::AlreadyRecording => {
                tracing::info!(target: LOG_TARGET, ?outcome, "журнал записи не открыт");
            }
        }
        outcome
    }

    /// Открывает журнал записи СЦЕНЫ (sim-04): тот же путь, что у видео, но без видеофайла — файл
    /// `<номер сцены>.journal.jsonl` лежит в каталоге сцены (E85). `make_start` зовётся, только если журнал включён.
    /// Исход возвращается как есть: `Off`, `Failed` и `AlreadyRecording` не сливаются, но сцена от них не зависит
    /// (журнал только наблюдает; в итоге сцены будет записано, что журнала нет и почему).
    pub fn begin_scene(&self, make_start: impl FnOnce(&RecorderIdentity) -> SceneJournalStart) -> BeginOutcome {
        let Some(target) = &self.target else {
            return BeginOutcome::Off;
        };
        if !target.sink.is_base_active() {
            return BeginOutcome::Off;
        }
        if self.started.swap(false, Ordering::AcqRel) {
            tracing::warn!(target: LOG_TARGET, "журнал прежней записи не был закрыт: закрываю перед журналом сцены");
            log_end(target.service.end_recording(RecordingJournalEnd::now()));
        }
        let outcome = target.service.begin_scene_recording(make_start(&target.identity));
        match &outcome {
            BeginOutcome::Started { path } => {
                self.started.store(true, Ordering::Release);
                tracing::info!(target: LOG_TARGET, path = %path.display(), "журнал сцены открыт");
            }
            BeginOutcome::Failed(failure) => {
                tracing::warn!(target: LOG_TARGET, %failure, "журнал сцены не открылся: сцена идёт без него");
            }
            BeginOutcome::Off | BeginOutcome::AlreadyRecording => {
                tracing::info!(target: LOG_TARGET, ?outcome, "журнал сцены не открыт");
            }
        }
        outcome
    }

    /// Приёмник журнала для рекордера сцены (он пишет в него события сцены). Журнала нет — отключённый приёмник.
    pub fn sink(&self) -> JournalSink {
        self.target
            .as_ref()
            .map_or_else(JournalSink::disabled, |target| target.sink.clone())
    }

    /// Кто записывает (сборка и телефон) для манифеста сцены; `None` — журнала нет и идентичность неизвестна.
    pub fn identity(&self) -> Option<RecorderIdentity> {
        self.target.as_ref().map(|target| target.identity.clone())
    }

    /// Закрывает журнал записи (после того как файл видео закрыт и все пакеты записаны). `None` — этот рекордер
    /// журнал не открывал, закрывать нечего.
    pub fn end(&self) -> Option<EndOutcome> {
        let target = self.target.as_ref()?;
        if !self.started.swap(false, Ordering::AcqRel) {
            return None;
        }
        let outcome = target.service.end_recording(RecordingJournalEnd::now());
        log_end(outcome.clone());
        Some(outcome)
    }

    /// Уровень нагрева на этот момент для заголовка записи (`header.thermal_at_start`). `None` — журнала нет,
    /// тепловая политика не подключена или показаний ещё не было: поле в заголовке тогда не пишется.
    pub fn thermal_at_start(&self) -> Option<ThermalLevel> {
        self.target.as_ref()?.environment.thermal.level_now()
    }

    /// Среда на этот момент для заголовка записи: нагрев, питание, режим подсказки системе. Журнала нет — пусто.
    /// Ничего не ждёт и систему не читает (E10): питание — из свежего кэша выборки батареи, иначе поля нет.
    pub fn start_environment(&self) -> StartEnvironment {
        self.target
            .as_ref()
            .map_or_else(StartEnvironment::default, |target| target.environment.capture())
    }

    /// Включён ли журнал вообще (есть служба и общий тумблер включён): стоит ли готовить заголовок.
    pub fn is_active(&self) -> bool {
        self.target.as_ref().is_some_and(|target| target.sink.is_base_active())
    }

    /// Открыт ли журнал записи этого рекордера.
    pub fn is_open(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    /// Писать ли пакеты файла в журнал: `true`, пока открыт журнал этой записи (фиксируется на её старте, E14).
    /// Для системного MP4 (Kotlin) это флаг, который передаётся в сессию записи при открытии.
    pub fn packets_enabled(&self) -> bool {
        self.is_open()
    }

    /// Журнал пакетов для сессии записи файла выбранным муксером. Пустышка, если журнал записи не открыт.
    pub fn packet_journal(&self, backend: MuxerBackend) -> MuxPacketJournal {
        match &self.target {
            Some(target) if self.is_open() => MuxPacketJournal::new(target.sink.clone(), backend, target.time.clone()),
            Some(_) | None => MuxPacketJournal::disabled(),
        }
    }

    /// Действие человека или системы (`record_start`, `record_pause`, ...). Выключенный журнал `make` не вызывает.
    pub fn action(&self, record: ActionRecord) {
        if let Some(target) = &self.target {
            target.sink.emit_base(|| BaseRecord::Action(record));
        }
    }

    /// Событие-сбой (`arm_failed`, `attach_timeout`, `auto_stop`, `muxer_failure`). Не привязано к открытому журналу
    /// записи: сбой взвода вне записи попадает в предысторию (E6).
    pub fn event(&self, record: EventRecord) {
        if let Some(target) = &self.target {
            target.sink.emit_base(|| BaseRecord::Event(record));
        }
    }
}

fn log_end(outcome: EndOutcome) {
    match outcome {
        EndOutcome::Finished(summary) => {
            tracing::info!(
                target: LOG_TARGET,
                path = %summary.path.display(),
                records = summary.records_written,
                lost = summary.records_lost,
                "журнал записи закрыт"
            );
            if summary.write_failed {
                tracing::warn!(target: LOG_TARGET, path = %summary.path.display(), "запись журнала на диск прерывалась: часть записей потеряна");
            }
        }
        EndOutcome::NotRecording => tracing::warn!(target: LOG_TARGET, "служба журнала не знала об открытой записи"),
        EndOutcome::Failed(failure) => {
            tracing::warn!(target: LOG_TARGET, %failure, "конец журнала записи не подтверждён");
        }
    }
}
