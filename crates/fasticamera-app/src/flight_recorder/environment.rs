//! Питание и батарея в журнале (решение FR24): запись `power_sample` на КАЖДОЕ показание монитора нагрева и
//! состояние питания для заголовка записи.
//!
//! # Кто чем владеет
//! [`EnvironmentSampler`] — владелец выборки: принимает показание монитора нагрева, читает батарею на СВОЁМ потоке
//! (`fasticamera-journal-power`, см. [`super::environment_worker`]) и отдаёт запись основы. Он же держит кэш
//! последнего прочитанного состояния батареи (для `header.power_at_start`) и счётчики. Маршрутизатор событий
//! только передаёт показание ([`EnvironmentSampler::note_thermal_reading`]) и ничего не читает: чтение липкого
//! намерения — вызов в систему (binder), ему нечего делать на потоке маршрутизатора.
//!
//! # Путь показания
//! монитор нагрева (`fasticamera-thermal`, `ShellEvent::ThermalStatus`) → маршрутизатор
//! ([`super::thermal::ThermalJournal::note_reading`], только если журнал включён) → ограниченный ящик
//! (`try_send`, без ожидания) → поток `fasticamera-journal-power`: чтение батареи → `JournalSink::emit_base`.
//! Время записи `t` ставит приёмник в момент отдачи, то есть после чтения батареи (миллисекунды позже показания).
//!
//! # Инварианты
//! * Журнал выключен — ни передачи, ни чтения батареи: ноль работы (E13). Включился — одно чтение ради кэша
//!   (без записи `power_sample`), чтобы старту записи было что положить в заголовок.
//! * Старт записи не ждёт никогда (E10): заголовок берёт свежий кэш или остаётся без `power_at_start`.
//! * Источник батареи не подключён (тесты, сценарии без оболочки) — записи `power_sample` нет вовсе:
//!   нечего читать. Источник подключён, но чтение не удалось — запись ЕСТЬ, батарейные поля `unknown`, ошибка
//!   считается и громко пишется в лог (не на каждый сбой подряд, см. [`warn_turn`]).
//! * Журнал только наблюдает (E10): ящик полон — показание теряется со счётчиком и предупреждением, а не
//!   задерживает маршрутизатор.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use frame_journal::{JournalSink, PowerAtStart};
use shell_contract::power::{BatteryState, BatteryStateSource};
use shell_contract::thermal::ThermalReading;
use shell_contract::turns;

use super::environment_mapping::power_at_start_of;
use super::environment_worker::{Job, WorkerContext, run_worker};

const LOG_TARGET: &str = "fasticamera::flight_recorder";
/// Страховка от зависшего потока чтения в пошаговом режиме.
const STEPPED_FLUSH_WAIT: Duration = Duration::from_secs(30);
const THREAD_NAME: &str = "fasticamera-journal-power";

/// Настройки выборки. Собираются из конфига запуска (`flight_recorder.environment`, см. [`super::launch_environment`])
/// и периода монитора нагрева.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvironmentSettings {
    /// Размер ящика показаний (не меньше 1).
    pub mailbox_capacity: usize,
    /// Старше этого кэш для заголовка не годится.
    pub max_cache_age: Duration,
    /// Каждое какое повторение сбоя (и переполнения ящика) пишется в лог; 1 — каждое.
    pub warn_every: u64,
}

/// Нужно ли писать в лог `occurrence`-е (с единицы) повторение одного и того же сбоя: первое — всегда, дальше
/// каждое `every`-е. Так сбой каждые 2 с не забивает лог, но и не замолкает навсегда.
pub fn warn_turn(occurrence: u64, every: u64) -> bool {
    occurrence != 0 && (occurrence - 1).is_multiple_of(every.max(1))
}

/// Последнее успешное чтение батареи и когда оно сделано.
#[derive(Debug, Clone, Copy)]
struct CachedBattery {
    state: BatteryState,
    read_at: Instant,
}

/// Счётчики выборки (диагностика и тесты).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EnvironmentCounters {
    /// Записей `power_sample`, отданных приёмнику.
    pub samples_emitted: u64,
    /// Неудачных чтений батареи (включая чтения для заголовка).
    pub battery_read_failures: u64,
    /// Показаний монитора, потерянных из-за переполненного ящика или остановившегося потока.
    pub readings_dropped: u64,
    /// Стартов записи, у которых заголовок остался без `power_at_start` (кэш пуст или несвеж).
    pub headers_without_power: u64,
}

/// Общее состояние выборки: его делят маршрутизатор, рекордер видео и поток чтения.
#[derive(Debug)]
pub(super) struct SamplerState {
    pub(super) sink: JournalSink,
    cache: Mutex<Option<CachedBattery>>,
    samples_emitted: AtomicU64,
    battery_read_failures: AtomicU64,
    readings_dropped: AtomicU64,
    headers_without_power: AtomicU64,
}

impl SamplerState {
    fn new(sink: JournalSink) -> Self {
        Self {
            sink,
            cache: Mutex::new(None),
            samples_emitted: AtomicU64::new(0),
            battery_read_failures: AtomicU64::new(0),
            readings_dropped: AtomicU64::new(0),
            headers_without_power: AtomicU64::new(0),
        }
    }

    fn lock_cache(&self) -> MutexGuard<'_, Option<CachedBattery>> {
        // Под замком только замена значения: паника внутри невозможна, чужая паника кэш не портит.
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Кладёт свежее чтение в кэш (зовёт поток чтения).
    pub(super) fn remember_battery(&self, state: BatteryState) {
        *self.lock_cache() = Some(CachedBattery {
            state,
            read_at: Instant::now(),
        });
    }

    /// Состояние из кэша, если оно не старше `max_age`.
    pub(super) fn fresh_battery(&self, max_age: Duration) -> Option<BatteryState> {
        let cached = (*self.lock_cache())?;
        // Настоящее время в пошаговом режиме ничего не решает: прочитанное остаётся свежим.
        (turns::driven_by_steps() || cached.read_at.elapsed() <= max_age).then_some(cached.state)
    }

    pub(super) fn count_emitted_sample(&self) {
        self.samples_emitted.fetch_add(1, Ordering::Relaxed);
    }

    /// Учитывает неудачное чтение; возвращает общее число сбоев.
    pub(super) fn count_battery_read_failure(&self) -> u64 {
        self.battery_read_failures.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn count_dropped_reading(&self) -> u64 {
        self.readings_dropped.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Учитывает заголовок без питания; возвращает общее число таких заголовков.
    fn count_header_without_power(&self) -> u64 {
        self.headers_without_power.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn counters(&self) -> EnvironmentCounters {
        EnvironmentCounters {
            samples_emitted: self.samples_emitted.load(Ordering::Relaxed),
            battery_read_failures: self.battery_read_failures.load(Ordering::Relaxed),
            readings_dropped: self.readings_dropped.load(Ordering::Relaxed),
            headers_without_power: self.headers_without_power.load(Ordering::Relaxed),
        }
    }
}

/// Подключённый источник: ящик потока чтения и настройки. Появляется один раз, при подключении источника.
struct Attached {
    jobs: SyncSender<Job>,
    settings: EnvironmentSettings,
}

/// Владелец выборки питания и батареи. Дёшево клонируется; клоны делят состояние и поток чтения.
/// Поток чтения живёт, пока жив хоть один клон: последний клон закрывает ящик, и поток выходит сам.
#[derive(Clone)]
pub struct EnvironmentSampler {
    state: Arc<SamplerState>,
    /// Источник подключается один раз и позже журнала (оболочка ставится после `initialize`).
    attached: Arc<OnceLock<Attached>>,
}

impl EnvironmentSampler {
    /// Выборка без источника: пока он не подключён, записей `power_sample` и состояния для заголовка нет.
    pub fn new(sink: JournalSink) -> Self {
        Self {
            state: Arc::new(SamplerState::new(sink)),
            attached: Arc::new(OnceLock::new()),
        }
    }

    /// Подключает источник батареи и запускает поток чтения. `false` — источник уже подключён или поток не
    /// создан (причина в логе); тогда выборка остаётся без записей.
    pub fn attach_source(&self, source: Arc<dyn BatteryStateSource>, settings: EnvironmentSettings) -> bool {
        let (jobs, mailbox) = sync_channel(settings.mailbox_capacity.max(1));
        let context = WorkerContext::new(
            Arc::clone(&self.state),
            source,
            settings.warn_every,
            settings.max_cache_age,
        );
        if self.attached.set(Attached { jobs, settings }).is_err() {
            tracing::warn!(target: LOG_TARGET, "источник батареи уже подключён: второй не принят");
            return false;
        }
        let spawned = spawn_worker(context, mailbox);
        // Журнал мог быть включён раньше, чем подключилась оболочка: кэш нужен и в этом случае.
        self.note_journal_enabled();
        spawned
    }

    /// Журнал мог только что включиться: просит поток чтения прогреть кэш батареи (одно чтение, без записи
    /// `power_sample`). Не ждёт. Журнал выключен или источника нет — ничего не делает (ноль работы, E13); кэш уже
    /// свежий — поток чтения ничего не читает.
    pub fn note_journal_enabled(&self) {
        if !self.state.sink.is_base_active() {
            return;
        }
        let Some(attached) = self.attached.get() else {
            return;
        };
        if self.state.fresh_battery(attached.settings.max_cache_age).is_some() {
            return;
        }
        if attached.jobs.try_send(Job::WarmCache).is_err() {
            // Ящик полон показаниями или поток остановился: кэш наполнят следующие показания монитора.
            tracing::debug!(target: LOG_TARGET, "прогрев кэша батареи не принят потоком чтения");
        }
    }

    /// Передаёт показание монитора нагрева потоку чтения. Зовётся с потока маршрутизатора: не читает систему и не
    /// ждёт. Журнал выключен или источник не подключён — ничего не делает.
    pub fn note_thermal_reading(&self, reading: &ThermalReading) {
        if !self.state.sink.is_base_active() {
            return;
        }
        let Some(attached) = self.attached.get() else {
            return;
        };
        match attached.jobs.try_send(Job::Sample(*reading)) {
            // Пошаговый режим: запись питания должна лечь в журнал на этом ходу, а не когда успеет поток чтения.
            Ok(()) if turns::driven_by_steps() => {
                if !self.flush(STEPPED_FLUSH_WAIT) {
                    self.note_dropped("поток чтения батареи не обработал показание за срок");
                }
            }
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.note_dropped("ящик показаний полон: поток чтения батареи не успевает"),
            Err(TrySendError::Disconnected(_)) => self.note_dropped("поток чтения батареи остановился"),
        }
    }

    /// Питание для заголовка записи: СВЕЖИЙ кэш потока чтения, иначе `None` (поля в заголовке нет, причина в логе).
    /// Не ждёт и систему не читает: старт записи не должен зависеть от журнала (E10). Кэш греет поток чтения при
    /// включении журнала ([`Self::note_journal_enabled`]) и каждым показанием монитора.
    pub fn power_at_start(&self) -> Option<PowerAtStart> {
        let attached = self.attached.get()?;
        if let Some(state) = self.state.fresh_battery(attached.settings.max_cache_age) {
            return Some(power_at_start_of(&state));
        }
        let without_power = self.state.count_header_without_power();
        if warn_turn(without_power, attached.settings.warn_every) {
            tracing::warn!(
                target: LOG_TARGET,
                without_power,
                "питание для заголовка неизвестно (кэш батареи пуст или несвеж): заголовок без power_at_start"
            );
        }
        None
    }

    /// Ждёт, пока поток чтения обработает всё, что принято до этого вызова (тесты и остановка). Источника нет —
    /// ждать нечего, `true`. `false` — поток не успел за `timeout` или остановился.
    pub fn flush(&self, timeout: Duration) -> bool {
        let Some(attached) = self.attached.get() else {
            return true;
        };
        let (reply, answer) = sync_channel(1);
        let deadline = Instant::now() + timeout;
        // Ящик может быть полон: `try_send` в цикле до срока, а не блокировка без предела.
        let mut job = Job::Flush(reply);
        loop {
            match attached.jobs.try_send(job) {
                Ok(()) => break,
                Err(TrySendError::Full(returned)) if Instant::now() < deadline => {
                    job = returned;
                    thread::yield_now();
                }
                Err(_) => return false,
            }
        }
        answer
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok()
    }

    /// Счётчики с начала жизни выборки.
    pub fn counters(&self) -> EnvironmentCounters {
        self.state.counters()
    }

    fn note_dropped(&self, reason: &str) {
        let dropped = self.state.count_dropped_reading();
        let every = self.attached.get().map_or(1, |attached| attached.settings.warn_every);
        if warn_turn(dropped, every) {
            tracing::warn!(target: LOG_TARGET, dropped, reason, "показание нагрева не попало в журнал питания");
        }
    }
}

impl Default for EnvironmentSampler {
    /// Выборка без журнала и без источника: всё — пустые вызовы.
    fn default() -> Self {
        Self::new(JournalSink::disabled())
    }
}

/// Запускает поток чтения. Не создался — громкий лог, выборка остаётся без записей.
fn spawn_worker(context: WorkerContext, mailbox: Receiver<Job>) -> bool {
    let spawned = thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || run_worker(&context, &mailbox));
    match spawned {
        Ok(_detached) => true,
        Err(error) => {
            tracing::error!(target: LOG_TARGET, %error, "поток чтения батареи для журнала не создан: power_sample не пишется");
            false
        }
    }
}

#[cfg(test)]
#[path = "environment_tests.rs"]
pub(crate) mod tests;
