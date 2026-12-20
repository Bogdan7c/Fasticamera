//! Владелец чтения тока: источник, жизнь потока чтения, счётчики.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use frame_journal::JournalSink;
use shell_contract::power::BatterySampleSource;

use super::DeviceCurrentConvention;
use super::worker::run_worker;

const LOG_TARGET: &str = "fasticamera::flight_recorder";
/// Имя потока (видно в `top -H` и в отчёте паники).
const THREAD_NAME: &str = "fasticamera-journal-current";

/// Настройки чтения: период (из конфига запуска), правила устройства (из конфига замера тока) и учёт повторов сбоя.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryCurrentSettings {
    /// Период чтения тока.
    pub period: Duration,
    /// Единица и знак тока этого устройства.
    pub convention: DeviceCurrentConvention,
    /// Каждое какое повторение сбоя чтения пишется в лог; 1 — каждое.
    pub warn_every: u64,
}

/// Счётчики чтения (диагностика и тесты).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BatteryCurrentCounters {
    /// Записей `battery_current`, отданных приёмнику.
    pub samples_emitted: u64,
    /// Неудачных чтений батареи (записи на них нет).
    pub read_failures: u64,
    /// Узлы сетки периода, пропущенные из-за опоздания потока (долгий binder, заморозка).
    pub missed_ticks: u64,
    /// Сколько раз запускался поток чтения (ноль — журнал не включался или источника нет).
    pub workers_started: u64,
    /// Идёт ли поток чтения сейчас.
    pub worker_running: bool,
}

/// Состояние потока чтения. Меняется только под замком [`Shared::worker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerSlot {
    /// Потока нет.
    Idle,
    /// Поток запущен и ещё не вышел.
    Running,
}

/// Подключённый источник: появляется один раз, позже журнала (оболочка ставится после `initialize`).
pub(super) struct Attached {
    pub(super) source: Arc<dyn BatterySampleSource>,
    pub(super) settings: BatteryCurrentSettings,
}

/// Общее состояние: его делят владельцы-клоны и поток чтения (поток держит только слабую ссылку).
pub(super) struct Shared {
    pub(super) sink: JournalSink,
    pub(super) attached: OnceLock<Attached>,
    worker: Mutex<WorkerSlot>,
    samples_emitted: AtomicU64,
    read_failures: AtomicU64,
    missed_ticks: AtomicU64,
    workers_started: AtomicU64,
}

impl Shared {
    fn lock_worker(&self) -> MutexGuard<'_, WorkerSlot> {
        // Под замком только замена значения: паника внутри невозможна, чужая паника слот не портит.
        self.worker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Поток чтения зовёт перед каждым чтением: журнал выключен — слот освобождается (под тем же замком, под которым
    /// [`BatteryCurrentSampler::note_journal_active`] решает, запускать ли поток), и поток обязан выйти.
    pub(super) fn retire_if_journal_off(&self) -> bool {
        let mut slot = self.lock_worker();
        if self.sink.is_base_active() {
            return false;
        }
        *slot = WorkerSlot::Idle;
        true
    }

    /// Поток уходит по другой причине (владельцев не осталось, источник пропал): слот освобождается.
    pub(super) fn retire_unconditionally(&self) {
        *self.lock_worker() = WorkerSlot::Idle;
    }

    pub(super) fn count_emitted(&self) {
        self.samples_emitted.fetch_add(1, Ordering::Relaxed);
    }

    /// Учитывает неудачное чтение; возвращает общее число сбоев.
    pub(super) fn count_read_failure(&self) -> u64 {
        self.read_failures.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) fn count_missed_ticks(&self, missed: u64) {
        self.missed_ticks.fetch_add(missed, Ordering::Relaxed);
    }
}

/// Владелец чтения тока. Дёшево клонируется; клоны делят состояние и поток чтения. Поток живёт, пока жив хоть один
/// клон и пока журнал включён.
#[derive(Clone)]
pub struct BatteryCurrentSampler {
    shared: Arc<Shared>,
}

impl BatteryCurrentSampler {
    /// Чтение без источника: пока он не подключён, записей `battery_current` нет и потока тоже.
    pub fn new(sink: JournalSink) -> Self {
        Self {
            shared: Arc::new(Shared {
                sink,
                attached: OnceLock::new(),
                worker: Mutex::new(WorkerSlot::Idle),
                samples_emitted: AtomicU64::new(0),
                read_failures: AtomicU64::new(0),
                missed_ticks: AtomicU64::new(0),
                workers_started: AtomicU64::new(0),
            }),
        }
    }

    /// Подключает источник. Журнал уже мог быть включён раньше оболочки — тогда поток запускается сразу.
    /// `false` — источник уже подключён (второй не принят, причина в логе).
    pub fn attach_source(&self, source: Arc<dyn BatterySampleSource>, settings: BatteryCurrentSettings) -> bool {
        if self.shared.attached.set(Attached { source, settings }).is_err() {
            tracing::warn!(target: LOG_TARGET, "источник тока батареи уже подключён: второй не принят");
            return false;
        }
        self.note_journal_active();
        true
    }

    /// Журнал мог только что включиться: запускает поток чтения, если он нужен и ещё не идёт. Не ждёт чтения.
    /// Журнал выключен или источника нет — ничего не делает (ни потока, ни вызовов платформы).
    ///
    /// Зовут те, кто применяет желаемое состояние журнала (поток управления журналом); выключение сюда не приходит —
    /// поток чтения сам видит его перед каждым чтением и выходит.
    pub fn note_journal_active(&self) {
        if !self.shared.sink.is_base_active() || self.shared.attached.get().is_none() {
            return;
        }
        let mut slot = self.shared.lock_worker();
        if *slot == WorkerSlot::Running {
            return;
        }
        let weak = Arc::downgrade(&self.shared);
        let spawned = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || run_worker(&weak));
        match spawned {
            Ok(_detached) => {
                *slot = WorkerSlot::Running;
                self.shared.workers_started.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, "поток чтения тока батареи не создан: battery_current не пишется");
            }
        }
    }

    /// Счётчики с начала жизни.
    pub fn counters(&self) -> BatteryCurrentCounters {
        BatteryCurrentCounters {
            samples_emitted: self.shared.samples_emitted.load(Ordering::Relaxed),
            read_failures: self.shared.read_failures.load(Ordering::Relaxed),
            missed_ticks: self.shared.missed_ticks.load(Ordering::Relaxed),
            workers_started: self.shared.workers_started.load(Ordering::Relaxed),
            worker_running: *self.shared.lock_worker() == WorkerSlot::Running,
        }
    }
}
