//! Почтовый ящик пакетов от потока чтения `ffmpeg` к тому, кто их забирает.
//!
//! Ждать здесь можно только настоящее время: внешний процесс в очереди ходов не участвует, и участник, которому нужен
//! пакет, ждёт его внутри своего хода (`sim-10`).

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Чем кончился поток пакетов.
#[derive(Debug, Clone)]
enum StreamEnd {
    /// Кодер отработал весь поданный вход и вышел без ошибки.
    Completed,
    /// Кодер упал или отдал поток, который не разобрать; текст — причина с хвостом его stderr.
    Failed(String),
}

/// Что взяли из ящика.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Taken<Packet> {
    /// Очередной пакет.
    Packet(Packet),
    /// Пакета за отведённый срок не появилось.
    Empty,
    /// Поток кончился штатно, пакетов больше не будет.
    Completed,
    /// Кодер упал.
    Failed(String),
}

#[derive(Debug)]
struct OutboxState<Packet> {
    packets: VecDeque<Packet>,
    end: Option<StreamEnd>,
}

/// Очередь пакетов с признаком конца.
#[derive(Debug)]
pub(super) struct Outbox<Packet> {
    state: Mutex<OutboxState<Packet>>,
    changed: Condvar,
}

impl<Packet> Default for Outbox<Packet> {
    fn default() -> Self {
        Self {
            state: Mutex::new(OutboxState {
                packets: VecDeque::new(),
                end: None,
            }),
            changed: Condvar::new(),
        }
    }
}

impl<Packet> Outbox<Packet> {
    pub(super) fn push(&self, packet: Packet) {
        self.lock().packets.push_back(packet);
        self.changed.notify_all();
    }

    pub(super) fn complete(&self) {
        self.end_with(StreamEnd::Completed);
    }

    pub(super) fn fail(&self, reason: String) {
        self.end_with(StreamEnd::Failed(reason));
    }

    /// Причина отказа, если кодер уже упал. Конец потока до забора пакетов штатным отказом не является.
    pub(super) fn failure(&self) -> Option<String> {
        match &self.lock().end {
            Some(StreamEnd::Failed(reason)) => Some(reason.clone()),
            Some(StreamEnd::Completed) | None => None,
        }
    }

    /// Берёт пакет, ожидая его не дольше `wait` настоящего времени (ноль — не ждать).
    ///
    /// Упавший кодер отвечает отказом, даже если пакеты ещё лежат: файл из них всё равно не будет целым.
    pub(super) fn take(&self, wait: Duration) -> Taken<Packet> {
        let guard = self.lock();
        let (mut state, _timed_out) = self
            .changed
            .wait_timeout_while(guard, wait, |state| state.packets.is_empty() && state.end.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(StreamEnd::Failed(reason)) = &state.end {
            return Taken::Failed(reason.clone());
        }
        match state.packets.pop_front() {
            Some(packet) => Taken::Packet(packet),
            None if state.end.is_some() => Taken::Completed,
            None => Taken::Empty,
        }
    }

    /// Первый объявленный конец остаётся: позднейший не подменяет причину.
    fn end_with(&self, end: StreamEnd) {
        self.lock().end.get_or_insert(end);
        self.changed.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, OutboxState<Packet>> {
        // Каждое изменение состояния завершено до снятия замка: чужая паника его не портит.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
