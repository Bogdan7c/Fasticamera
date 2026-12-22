//! Точки ожидания потоков приложения: одни и те же вызовы для живого и пошагового режима.

use std::io;
#[cfg(not(target_os = "android"))]
use std::sync::mpsc::TryRecvError;
use std::sync::mpsc::{Receiver, RecvError, RecvTimeoutError};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(not(target_os = "android"))]
use super::seat::{self, Seat};

/// Одно ожидание потока: от «дел нет» до «дело появилось».
///
/// Создаётся ОДИН раз перед циклом «проверил — поспал — проверил», а не на каждый сон: по числу начатых ожиданий
/// водитель узнаёт, сделал ли поток что-нибудь за ход. Поток, который проверил и снова заснул в том же ожидании, не
/// работал.
#[derive(Debug)]
#[must_use = "ожидание начинается, чтобы в нём спать"]
pub struct Wait {
    limit: Option<Limit>,
    #[cfg(not(target_os = "android"))]
    seat: Option<Seat>,
}

/// Предел всего ожидания. В живом режиме — по настоящим часам, в пошаговом — по часам водителя: иначе занятый
/// процессор менял бы исход ожидания.
#[derive(Debug, Clone, Copy)]
struct Limit {
    started: Instant,
    length: Duration,
}

impl Wait {
    /// Ожидание без предела. Часы не читает.
    #[inline]
    pub fn begin() -> Self {
        Self {
            limit: None,
            #[cfg(not(target_os = "android"))]
            seat: seat::begin_wait(),
        }
    }

    /// Ожидание не дольше `length`.
    #[inline]
    pub fn begin_limited(length: Duration) -> Self {
        let mut wait = Self::begin();
        wait.limit = Some(Limit {
            started: wait.now(),
            length,
        });
        wait
    }

    /// Сколько осталось до предела; `None` — предела нет, ноль — вышел.
    #[inline]
    pub fn remaining(&self) -> Option<Duration> {
        let limit = self.limit?;
        Some(
            limit
                .length
                .saturating_sub(self.now().saturating_duration_since(limit.started)),
        )
    }

    /// Вышел ли предел.
    #[inline]
    pub fn expired(&self) -> bool {
        self.remaining().is_some_and(|left| left.is_zero())
    }

    /// Спит на `wake`, отпустив замок, — не дольше предела ожидания. Проснуться может раньше и без причины:
    /// вызывающий обязан перепроверить своё условие.
    #[inline]
    pub fn sleep<'a, T>(&self, mutex: &'a Mutex<T>, wake: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        self.sleep_at_most(mutex, wake, guard, self.remaining())
    }

    /// Как [`Wait::sleep`], но с собственным сроком этого сна (например, посчитанным по порту часов).
    ///
    /// В пошаговом режиме срок не важен: водитель даёт ход после каждого сдвига часов, и поток сам увидит, что время
    /// пришло.
    #[inline]
    pub fn sleep_at_most<'a, T>(
        &self,
        mutex: &'a Mutex<T>,
        wake: &Condvar,
        guard: MutexGuard<'a, T>,
        real_limit: Option<Duration>,
    ) -> MutexGuard<'a, T> {
        #[cfg(not(target_os = "android"))]
        if let Some(seat) = self.seat.as_ref().filter(|seat| seat.is_driven()) {
            // Замок отпускается на всё время чужих ходов: иначе тот, кому дали ход, не смог бы положить сюда дело.
            drop(guard);
            seat.hand_over_turn();
            // Ход вернулся или водитель распустил очередь — в обоих случаях условие надо проверить заново.
            return mutex.lock().unwrap_or_else(PoisonError::into_inner);
        }
        #[cfg(target_os = "android")]
        let _ = mutex;
        match real_limit {
            Some(limit) => {
                wake.wait_timeout(guard, limit)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            None => wake.wait(guard).unwrap_or_else(PoisonError::into_inner),
        }
    }

    /// Пауза между двумя проверками чужого состояния (опрос). Пределом ожидания не обрезается: последняя проверка
    /// бывает и после него, и ответ, пришедший в эту паузу, ещё принимается.
    #[inline]
    pub fn pause(&self, period: Duration) {
        #[cfg(not(target_os = "android"))]
        if let Some(seat) = self.seat.as_ref().filter(|seat| seat.is_driven()) {
            seat.hand_over_turn();
            return;
        }
        thread::sleep(period);
    }

    /// «Сейчас» для предела этого ожидания.
    #[inline]
    fn now(&self) -> Instant {
        #[cfg(not(target_os = "android"))]
        if let Some(seat) = &self.seat {
            return seat.now();
        }
        Instant::now()
    }
}

/// Запускает поток приложения. В пошаговом режиме место в очереди занимает СОЗДАЮЩИЙ поток, поэтому порядок мест не
/// зависит от того, какой из новых потоков проснулся первым.
#[inline]
pub fn spawn<Output, Body>(builder: thread::Builder, body: Body) -> io::Result<JoinHandle<Output>>
where
    Body: FnOnce() -> Output + Send + 'static,
    Output: Send + 'static,
{
    #[cfg(not(target_os = "android"))]
    if let Some(reserved) = seat::reserve_for_child() {
        return builder.spawn(move || {
            let _occupied = reserved.occupy();
            body()
        });
    }
    builder.spawn(body)
}

/// Ждёт сообщение без предела.
#[inline]
pub fn recv<Message>(receiver: &Receiver<Message>) -> Result<Message, RecvError> {
    #[cfg(not(target_os = "android"))]
    if driven() {
        let wait = Wait::begin();
        loop {
            match receiver.try_recv() {
                Ok(message) => return Ok(message),
                Err(TryRecvError::Disconnected) => return Err(RecvError),
                Err(TryRecvError::Empty) if wait.still_driven() => wait.pause(Duration::ZERO),
                // Очередь распустили посреди ожидания: дальше обычный сон.
                Err(TryRecvError::Empty) => return receiver.recv(),
            }
        }
    }
    receiver.recv()
}

/// Ждёт сообщение не дольше `limit`.
#[inline]
pub fn recv_timeout<Message>(receiver: &Receiver<Message>, limit: Duration) -> Result<Message, RecvTimeoutError> {
    #[cfg(not(target_os = "android"))]
    if driven() {
        if limit.is_zero() {
            // Заглянуть в пустой канал — не работа: иначе холостой опрос не дал бы водителю дождаться тишины.
            return receiver.try_recv().map_err(|error| match error {
                TryRecvError::Empty => RecvTimeoutError::Timeout,
                TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
            });
        }
        let wait = Wait::begin_limited(limit);
        loop {
            match receiver.try_recv() {
                Ok(message) => return Ok(message),
                Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
                Err(TryRecvError::Empty) if wait.expired() => return Err(RecvTimeoutError::Timeout),
                Err(TryRecvError::Empty) if wait.still_driven() => wait.pause(Duration::ZERO),
                Err(TryRecvError::Empty) => return receiver.recv_timeout(limit),
            }
        }
    }
    receiver.recv_timeout(limit)
}

/// Дожидается конца потока, созданного через [`spawn`].
#[inline]
pub fn join<Output>(thread: JoinHandle<Output>) -> thread::Result<Output> {
    #[cfg(not(target_os = "android"))]
    if driven() {
        let wait = Wait::begin();
        // Завершающемуся потоку тоже нужен ход: просто ждать его нельзя.
        while !thread.is_finished() && wait.still_driven() {
            wait.pause(Duration::ZERO);
        }
    }
    thread.join()
}

#[cfg(not(target_os = "android"))]
#[inline]
fn driven() -> bool {
    seat::current().is_some()
}

#[cfg(not(target_os = "android"))]
impl Wait {
    /// Ведёт ли ещё водитель поток, начавший это ожидание.
    fn still_driven(&self) -> bool {
        self.seat.as_ref().is_some_and(Seat::is_driven)
    }
}
