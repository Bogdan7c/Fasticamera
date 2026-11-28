//! Фоновая запись настроек: поток рендера диск не ждёт.
//!
//! Схема «почтовый ящик на одно письмо»: `request_save` кладёт последнее содержимое и будит
//! поток; если прежнее ещё не взято, оно ЗАМЕНЯЕТСЯ («последний побеждает»). Между записями
//! выдерживается `min_write_interval`: серия правок (например, перетаскивание ползунка)
//! склеивается в одну запись. При закрытии и `flush` пауза пропускается — дописываем сразу.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::document::SettingsContent;
use crate::file::{LOG_TARGET, SaveCommit, SaveFailure, SettingsFile};

/// Имя потока записи.
const WRITER_THREAD_NAME: &str = "fasticamera-settings";
/// Сколько исходов записи помнить до `drain`: старые вытесняются. `[estimate]`
const OUTCOME_QUEUE_CAPACITY: usize = 32;

/// Исход одной записи на диск (для диагностики).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistenceOutcome {
    /// Записано и подтверждено на диске.
    Saved,
    /// Файл заменён, но сброс каталога не подтверждён (данные не потеряны).
    SavedDirectoryUnconfirmed {
        /// Причина.
        reason: String,
    },
    /// Запись не удалась, прежний файл цел.
    Failed(SaveFailure),
}

/// Что стало с запросом на запись.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaveRequest {
    /// Принят (в пустой ящик или вместо ещё не записанного).
    Accepted,
    /// Поток закрыт или умер: запрос отброшен.
    Unavailable,
}

/// Чем закончилось ожидание дописывания.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlushResult {
    /// Всё принятое записано.
    Completed,
    /// Время ожидания вышло.
    TimedOut,
}

#[derive(Default)]
struct Mailbox {
    pending: Option<SettingsContent>,
    closed: bool,
    /// Поток прямо сейчас пишет на диск.
    writing: bool,
    /// Сколько вызовов `flush` ждут (пока >0, паузу между записями не выдерживаем).
    flush_waiters: u32,
    /// `write_pending_now` снял паузу для уже лежащего в ящике содержимого. Сбрасывается, когда поток
    /// забрал содержимое: следующие правки снова склеиваются обычным порядком.
    pause_released: bool,
}

struct Shared {
    mailbox: Mutex<Mailbox>,
    /// Будит поток записи.
    wake: Condvar,
    /// Будит ждущих `flush`.
    idle: Condvar,
    outcomes: Mutex<VecDeque<PersistenceOutcome>>,
    min_interval: Duration,
    flush_timeout: Duration,
}

impl Shared {
    fn lock_mailbox(&self) -> MutexGuard<'_, Mailbox> {
        // Паника другого потока не должна ронять запись: данные ящика остаются целыми.
        self.mailbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, outcome: PersistenceOutcome) {
        match &outcome {
            PersistenceOutcome::Saved => {}
            PersistenceOutcome::SavedDirectoryUnconfirmed { reason } => {
                tracing::warn!(target: LOG_TARGET, %reason, "настройки записаны, но каталог на диск не подтверждён");
            }
            PersistenceOutcome::Failed(failure) => {
                tracing::warn!(target: LOG_TARGET, %failure, "не удалось записать настройки");
            }
        }
        let mut queue = self.outcomes.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.len() >= OUTCOME_QUEUE_CAPACITY {
            queue.pop_front();
        }
        queue.push_back(outcome);
    }
}

/// Поток записи настроек.
#[derive(Debug)]
pub(crate) struct SettingsWriter {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Shared").finish_non_exhaustive()
    }
}

impl SettingsWriter {
    /// Запускает поток; `file` целиком переходит ему.
    pub(crate) fn spawn(file: SettingsFile, min_interval: Duration, flush_timeout: Duration) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            mailbox: Mutex::new(Mailbox::default()),
            wake: Condvar::new(),
            idle: Condvar::new(),
            outcomes: Mutex::new(VecDeque::new()),
            min_interval,
            flush_timeout,
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name(WRITER_THREAD_NAME.to_owned())
            .spawn(move || run_writer(&worker_shared, file))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    /// Кладёт содержимое в ящик. Не ждёт диск.
    pub(crate) fn request_save(&self, content: SettingsContent) -> SaveRequest {
        let mut mailbox = self.shared.lock_mailbox();
        if mailbox.closed || self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
            return SaveRequest::Unavailable;
        }
        mailbox.pending = Some(content);
        drop(mailbox);
        self.shared.wake.notify_one();
        SaveRequest::Accepted
    }

    /// Забирает накопленные исходы записей (старые первыми).
    pub(crate) fn drain_outcomes(&self) -> Vec<PersistenceOutcome> {
        let mut queue = self.shared.outcomes.lock().unwrap_or_else(PoisonError::into_inner);
        queue.drain(..).collect()
    }

    /// Снимает паузу между записями для уже принятого, но ещё не записанного содержимого. НЕ ждёт диск:
    /// запись выполнит поток, вызывающий возвращается сразу (в отличие от `flush`). Нужно, когда процесс
    /// может быть убит без предупреждения (уход в фон). Если ящик пуст, ничего не делает: пауза не
    /// «запасается» для будущих правок.
    pub(crate) fn release_write_pause(&self) {
        let mut mailbox = self.shared.lock_mailbox();
        if mailbox.pending.is_none() {
            return;
        }
        mailbox.pause_released = true;
        drop(mailbox);
        self.shared.wake.notify_all();
    }

    /// Ждёт, пока всё принятое будет записано (не дольше `flush_timeout`).
    pub(crate) fn flush(&self) -> FlushResult {
        let deadline = Instant::now() + self.shared.flush_timeout;
        let mut mailbox = self.shared.lock_mailbox();
        mailbox.flush_waiters += 1;
        self.shared.wake.notify_all();
        let result = loop {
            if mailbox.pending.is_none() && !mailbox.writing {
                break FlushResult::Completed;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break FlushResult::TimedOut;
            };
            mailbox = self
                .shared
                .idle
                .wait_timeout(mailbox, remaining)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        mailbox.flush_waiters -= 1;
        result
    }

    /// Закрывает приём, дописывает последнее и ждёт поток. Повторный вызов ничего не делает.
    pub(crate) fn close(&mut self) {
        self.shared.lock_mailbox().closed = true;
        self.shared.wake.notify_all();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::warn!(target: LOG_TARGET, "поток записи настроек завершился паникой");
        }
    }
}

impl Drop for SettingsWriter {
    fn drop(&mut self) {
        self.close();
    }
}

/// Тело потока: ждёт содержимое, выдерживает паузу, пишет; после закрытия дописывает последнее и выходит.
fn run_writer(shared: &Shared, mut file: SettingsFile) {
    let mut last_write_started: Option<Instant> = None;
    loop {
        let content = {
            let mut mailbox = shared.lock_mailbox();
            loop {
                if mailbox.pending.is_some() {
                    let urgent = mailbox.closed || mailbox.flush_waiters > 0 || mailbox.pause_released;
                    let pause = last_write_started
                        .map(|started| shared.min_interval.saturating_sub(started.elapsed()))
                        .filter(|remaining| !remaining.is_zero());
                    if let (false, Some(remaining)) = (urgent, pause) {
                        // Пока ждём, новые запросы заменяют ящик: серия правок склеивается.
                        mailbox = shared
                            .wake
                            .wait_timeout(mailbox, remaining)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0;
                        continue;
                    }
                    mailbox.writing = true;
                    mailbox.pause_released = false;
                    break mailbox.pending.take();
                }
                if mailbox.closed {
                    return;
                }
                mailbox = shared.wake.wait(mailbox).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let Some(content) = content else { continue };
        last_write_started = Some(Instant::now());
        // Диск пишем БЕЗ блокировки ящика: новые запросы за это время склеиваются.
        let outcome = match file.save(&content) {
            Ok(SaveCommit::Durable) => PersistenceOutcome::Saved,
            Ok(SaveCommit::DirectoryUnconfirmed(reason)) => PersistenceOutcome::SavedDirectoryUnconfirmed { reason },
            Err(failure) => PersistenceOutcome::Failed(failure),
        };
        shared.record(outcome);
        shared.lock_mailbox().writing = false;
        shared.idle.notify_all();
    }
}
