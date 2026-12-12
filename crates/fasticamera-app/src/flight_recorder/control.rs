//! Управляющий поток журнала: единственное место, откуда на журнал идут запросы с потока отрисовки/UI.
//!
//! # Зачем отдельный поток
//! `JournalService::set_desired` и `clear_journals` берут замок службы, могут запускать и останавливать поток записи
//! (`stop` ждёт его выхода) и трогают диск. Настройки (`SettingsRuntime::drive`) и исполнитель эффектов работают на
//! потоке рендера/UI, а он не ждёт ничего (инвариант 1 сессии). Поэтому запрос кладётся в «почтовый ящик», а
//! службу зовёт поток `fasticamera-journal-control`.
//!
//! # Почтовый ящик
//! Те же правила, что у писателя настроек (`app-config/src/writer.rs`): замок ящика держится только на «положить» и
//! «взять» (микросекунды), службу поток зовёт ПОСЛЕ отпускания замка. Два независимых слота:
//! * желаемое состояние — «последний побеждает» (быстрые щелчки тумблера склеиваются);
//! * очистка журналов — флаг; смена тумблера не стирает просьбу очистки и наоборот.
//!
//! Исходы (применено / очищено / сбой) копятся в короткой очереди [`ControlOutcome`] для диагностики и тестов и
//! пишутся в лог.
//!
//! `begin_recording`/`end_recording` сюда НЕ идут: их зовёт поток исполнения команд записи синхронно (исход нужен до
//! открытия кодера, а конец записи обязан опередить следующее начало), см. `recording_journal.rs`.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use frame_journal::{ClearOutcome, JournalDesired, JournalService};

const LOG_TARGET: &str = "fasticamera::flight_recorder";
/// Имя потока (видно в `top -H` и в отчёте паники).
const CONTROL_THREAD_NAME: &str = "fasticamera-journal-control";
/// Сколько исходов помнить до `drain_outcomes`: старые вытесняются. Просьбы редкие (щелчок человека), 32 с запасом.
const OUTCOME_QUEUE_CAPACITY: usize = 32;

/// Что делает управляющий поток сразу после того, как желаемое состояние передано службе (например, прогрев кэша
/// батареи, когда журнал включился). Зовётся на потоке `fasticamera-journal-control`, без замка ящика; обязан быть
/// быстрым и не ждать.
pub type AfterDesiredApplied = Box<dyn Fn() + Send + 'static>;

/// Исход исполненной просьбы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlOutcome {
    /// Желаемое состояние передано службе (во время записи служба сама отложит его до конца записи, E14).
    DesiredApplied(JournalDesired),
    /// Очистка завершилась.
    Cleared(ClearOutcome),
}

/// Принята ли просьба ящиком.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostOutcome {
    /// Просьба лежит в ящике (или заменила прежнюю того же вида).
    Posted,
    /// Потока нет (закрыт или не запустился): просьба отброшена.
    Unavailable,
}

#[derive(Default)]
struct Mailbox {
    desired: Option<JournalDesired>,
    clear_requested: bool,
    /// Поток прямо сейчас исполняет взятую просьбу (ящик уже пуст, но работа не закончена).
    busy: bool,
    closed: bool,
    outcomes: VecDeque<ControlOutcome>,
}

impl Mailbox {
    fn has_pending(&self) -> bool {
        self.desired.is_some() || self.clear_requested
    }
}

struct Shared {
    mailbox: Mutex<Mailbox>,
    /// Будит поток: появилась просьба или ящик закрыт.
    wake: Condvar,
    /// Будит ждущих простоя ([`ControlHandle::wait_until_idle`]).
    idle: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Mailbox> {
        // Паника другого потока не повод ронять камеру: данные ящика остаются целыми.
        self.mailbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Дешёвый клон для тех, кто шлёт просьбы (настройки, исполнитель эффектов).
#[derive(Clone)]
pub struct ControlHandle {
    shared: Arc<Shared>,
}

impl ControlHandle {
    /// Просит службу применить желаемое состояние. Не ждёт: кладёт в ящик, прежнее непринятое желание заменяется.
    pub fn post_desired(&self, desired: JournalDesired) -> PostOutcome {
        let mut mailbox = self.shared.lock();
        if mailbox.closed {
            return PostOutcome::Unavailable;
        }
        mailbox.desired = Some(desired);
        self.shared.wake.notify_one();
        PostOutcome::Posted
    }

    /// Просит удалить закрытые журналы. Не ждёт; повторная просьба до исполнения склеивается с прежней.
    pub fn post_clear(&self) -> PostOutcome {
        let mut mailbox = self.shared.lock();
        if mailbox.closed {
            return PostOutcome::Unavailable;
        }
        mailbox.clear_requested = true;
        self.shared.wake.notify_one();
        PostOutcome::Posted
    }

    /// Забирает накопленные исходы (диагностика и тесты).
    pub fn drain_outcomes(&self) -> Vec<ControlOutcome> {
        self.shared.lock().outcomes.drain(..).collect()
    }

    /// Ждёт, пока ящик пуст и поток ничего не исполняет, не дольше `timeout`. `true` — простой наступил.
    /// Нужна тестам и остановке процесса; на потоке рендера её звать нельзя.
    pub fn wait_until_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut mailbox = self.shared.lock();
        while mailbox.has_pending() || mailbox.busy {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, wait) = self
                .shared
                .idle
                .wait_timeout(mailbox, left)
                .unwrap_or_else(PoisonError::into_inner);
            mailbox = guard;
            if wait.timed_out() && (mailbox.has_pending() || mailbox.busy) {
                return false;
            }
        }
        true
    }
}

/// Владелец потока: пока жив, поток работает; при `Drop` дописывает ящик и выходит.
pub struct JournalControl {
    handle: ControlHandle,
    worker: Option<JoinHandle<()>>,
}

impl JournalControl {
    /// Запускает поток над службой. Ошибка создания потока возвращается: журнал тогда недоступен, камера — нет.
    /// `after_desired_applied` зовётся на этом потоке после каждой передачи желаемого состояния службе.
    pub fn spawn(service: Arc<JournalService>, after_desired_applied: AfterDesiredApplied) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            mailbox: Mutex::new(Mailbox::default()),
            wake: Condvar::new(),
            idle: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name(CONTROL_THREAD_NAME.to_owned())
            .spawn(move || run_control(&worker_shared, &service, &after_desired_applied))?;
        Ok(Self {
            handle: ControlHandle { shared },
            worker: Some(worker),
        })
    }

    /// Ручка для отправки просьб.
    pub fn handle(&self) -> ControlHandle {
        self.handle.clone()
    }
}

impl Drop for JournalControl {
    fn drop(&mut self) {
        self.handle.shared.lock().closed = true;
        self.handle.shared.wake.notify_one();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!(target: LOG_TARGET, "поток управления журналом завершился паникой");
        }
    }
}

/// Просьбы, взятые из ящика за один проход.
struct TakenRequests {
    desired: Option<JournalDesired>,
    clear: bool,
}

fn run_control(shared: &Shared, service: &JournalService, after_desired_applied: &AfterDesiredApplied) {
    loop {
        let taken = {
            let mut mailbox = shared.lock();
            while !mailbox.has_pending() && !mailbox.closed {
                mailbox = shared.wake.wait(mailbox).unwrap_or_else(PoisonError::into_inner);
            }
            if !mailbox.has_pending() {
                // Закрыт и ящик пуст.
                return;
            }
            mailbox.busy = true;
            TakenRequests {
                desired: mailbox.desired.take(),
                clear: std::mem::take(&mut mailbox.clear_requested),
            }
        };
        // Службу зовём БЕЗ замка ящика: она может ждать диск или поток записи, а ящик нужен потоку рендера.
        let outcomes = execute(service, taken, after_desired_applied);
        let mut mailbox = shared.lock();
        for outcome in outcomes {
            if mailbox.outcomes.len() >= OUTCOME_QUEUE_CAPACITY {
                mailbox.outcomes.pop_front();
            }
            mailbox.outcomes.push_back(outcome);
        }
        mailbox.busy = false;
        shared.idle.notify_all();
    }
}

/// Исполняет взятое: сначала желаемое состояние, затем очистка (так очистка видит уже применённое).
fn execute(
    service: &JournalService,
    taken: TakenRequests,
    after_desired_applied: &AfterDesiredApplied,
) -> Vec<ControlOutcome> {
    let mut outcomes = Vec::new();
    if let Some(desired) = taken.desired {
        service.set_desired(desired);
        after_desired_applied();
        tracing::info!(target: LOG_TARGET, ?desired, "желаемое состояние журнала передано службе");
        outcomes.push(ControlOutcome::DesiredApplied(desired));
    }
    if taken.clear {
        let outcome = service.clear_journals();
        match &outcome {
            ClearOutcome::Cleared(summary) => {
                tracing::info!(target: LOG_TARGET, ?summary, "журналы очищены");
            }
            ClearOutcome::Failed(failure) => {
                tracing::warn!(target: LOG_TARGET, %failure, "очистка журналов не удалась");
            }
        }
        outcomes.push(ControlOutcome::Cleared(outcome));
    }
    outcomes
}
