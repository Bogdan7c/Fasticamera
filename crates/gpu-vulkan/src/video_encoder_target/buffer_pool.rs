//! Пул буферов готовых кадров (только ПК): кто сейчас владеет буфером и когда его можно занять снова.
//!
//! Модуль ничего не знает о Vulkan: содержимое буфера — любой тип `B`, поэтому все правила (занятость, ожидание,
//! жизнь после отсоединения цели) проверяются обычными тестами без видеокарты.
//!
//! # Три состояния буфера
//! * свободен — его можно занять под следующий кадр;
//! * занят рендером — кадр записывается или ждёт своей отдачи; освободить его может только сам поток рендера;
//! * у приёмника — отдан арендой [`Lease`]; освободится, когда приёмник уронит аренду (с любого потока).
//!
//! Из этого следует правило ожидания: ждать имеет смысл, только пока хотя бы один буфер у приёмника. Если все заняты
//! самим рендером, ожидание заведомо кончилось бы по сроку, поэтому ответ сразу «занято»: рендер вернётся к своим
//! делам, отдаст готовые кадры и спросит снова.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use shell_contract::ready_frame::WhenBuffersAreTaken;

/// Кто сейчас владеет буфером.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BufferState {
    Free,
    Reserved,
    Lent,
}

/// Ответ на просьбу занять буфер.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reservation {
    /// Буфер с этим номером занят за вызывающим.
    Reserved(usize),
    /// Свободного нет, и ждать не велено (или нечего).
    Busy,
    /// Ждали указанный срок, приёмник так и не вернул ни одного буфера.
    TimedOut(Duration),
}

/// Общая часть пула: переживает сам пул, пока жива хоть одна аренда.
struct PoolShared<B> {
    buffers: Vec<B>,
    states: Mutex<Vec<BufferState>>,
    /// Звонит, когда приёмник вернул буфер.
    returned: Condvar,
}

impl<B> PoolShared<B> {
    /// Состояния под замком. Паника держателя замка не может оставить их противоречивыми (каждое изменение — одно
    /// присваивание), поэтому отравленный замок читается как обычный.
    fn states(&self) -> MutexGuard<'_, Vec<BufferState>> {
        self.states.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Пул буферов фиксированного размера.
pub(crate) struct BufferPool<B> {
    shared: Arc<PoolShared<B>>,
}

impl<B> BufferPool<B> {
    pub(crate) fn new(buffers: Vec<B>) -> Self {
        let states = vec![BufferState::Free; buffers.len()];
        Self {
            shared: Arc::new(PoolShared {
                buffers,
                states: Mutex::new(states),
                returned: Condvar::new(),
            }),
        }
    }

    /// Сколько буферов в пуле.
    pub(crate) fn len(&self) -> usize {
        self.shared.buffers.len()
    }

    /// Буфер по номеру (рендер пишет в тот, что занял).
    pub(crate) fn buffer(&self, index: usize) -> Option<&B> {
        self.shared.buffers.get(index)
    }

    /// Занимает свободный буфер. `when_taken` решает, что делать, когда все заняты; ожидание — настоящее время
    /// (приёмник — внешнее железо и процессы, виртуальные часы прогона его не двигают).
    pub(crate) fn reserve(&self, when_taken: WhenBuffersAreTaken) -> Reservation {
        let mut states = self.shared.states();
        if let WhenBuffersAreTaken::WaitAtMost(limit) = when_taken {
            let (waited, _) = self
                .shared
                .returned
                .wait_timeout_while(states, limit, |states| {
                    !states.contains(&BufferState::Free) && states.contains(&BufferState::Lent)
                })
                .unwrap_or_else(PoisonError::into_inner);
            states = waited;
        }
        if let Some(index) = states.iter().position(|state| *state == BufferState::Free)
            && let Some(state) = states.get_mut(index)
        {
            *state = BufferState::Reserved;
            return Reservation::Reserved(index);
        }
        match when_taken {
            // Ожидание кончилось, а у приёмника всё ещё лежат буферы: он не успел за отведённый срок.
            WhenBuffersAreTaken::WaitAtMost(limit) if states.contains(&BufferState::Lent) => {
                Reservation::TimedOut(limit)
            }
            WhenBuffersAreTaken::WaitAtMost(_) | WhenBuffersAreTaken::SkipFrame => Reservation::Busy,
        }
    }

    /// Отдаёт занятый буфер наружу. `None` — буфер с этим номером не занят рендером.
    pub(crate) fn lend(&self, index: usize) -> Option<Lease<B>> {
        let mut states = self.shared.states();
        let state = states.get_mut(index)?;
        if *state != BufferState::Reserved {
            return None;
        }
        *state = BufferState::Lent;
        Some(Lease {
            shared: Arc::clone(&self.shared),
            index,
        })
    }
}

/// Аренда буфера приёмником: пока жива, буфер никто не переписывает; `Drop` возвращает его в пул.
pub(crate) struct Lease<B> {
    shared: Arc<PoolShared<B>>,
    index: usize,
}

impl<B> Lease<B> {
    /// Арендованный буфер. `None` невозможен по построению (номер проверен при выдаче), но индексировать без
    /// проверки незачем.
    pub(crate) fn buffer(&self) -> Option<&B> {
        self.shared.buffers.get(self.index)
    }
}

impl<B> Drop for Lease<B> {
    fn drop(&mut self) {
        if let Some(state) = self.shared.states().get_mut(self.index) {
            *state = BufferState::Free;
        }
        self.shared.returned.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    fn pool(count: u8) -> BufferPool<u8> {
        BufferPool::new((0..count).collect())
    }

    fn reserved(pool: &BufferPool<u8>, when_taken: WhenBuffersAreTaken) -> usize {
        match pool.reserve(when_taken) {
            Reservation::Reserved(index) => index,
            other => panic!("буфер не занят: {other:?}"),
        }
    }

    #[test]
    fn a_lent_buffer_is_busy_until_the_receiver_drops_the_lease() {
        let pool = pool(2);
        let first = reserved(&pool, WhenBuffersAreTaken::SkipFrame);
        let second = reserved(&pool, WhenBuffersAreTaken::SkipFrame);
        assert_ne!(first, second, "один буфер не выдаётся дважды");
        let lease = pool.lend(first).expect("буфер занят рендером");
        assert_eq!(lease.buffer(), Some(&u8::try_from(first).expect("номер")));
        assert!(pool.lend(first).is_none(), "отданный буфер второй раз не отдаётся");
        assert_eq!(pool.reserve(WhenBuffersAreTaken::SkipFrame), Reservation::Busy);
        drop(lease);
        assert_eq!(reserved(&pool, WhenBuffersAreTaken::SkipFrame), first);
    }

    #[test]
    fn waiting_ends_when_the_receiver_returns_a_buffer_from_another_thread() {
        let pool = pool(1);
        let index = reserved(&pool, WhenBuffersAreTaken::SkipFrame);
        let lease = pool.lend(index).expect("занят");
        let receiver = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            drop(lease);
        });
        assert_eq!(reserved(&pool, WhenBuffersAreTaken::WaitAtMost(LONG)), index);
        receiver.join().expect("поток приёмника");
    }

    #[test]
    fn waiting_for_a_receiver_that_never_returns_times_out() {
        let pool = pool(1);
        let index = reserved(&pool, WhenBuffersAreTaken::SkipFrame);
        let _lease = pool.lend(index).expect("занят");
        let limit = Duration::from_millis(20);
        assert_eq!(
            pool.reserve(WhenBuffersAreTaken::WaitAtMost(limit)),
            Reservation::TimedOut(limit)
        );
    }

    #[test]
    fn nothing_is_waited_for_while_the_renderer_itself_holds_every_buffer() {
        let pool = pool(1);
        reserved(&pool, WhenBuffersAreTaken::SkipFrame);
        // Срок огромный: если бы пул ждал, тест бы завис; ответ обязан быть сразу.
        assert_eq!(pool.reserve(WhenBuffersAreTaken::WaitAtMost(LONG)), Reservation::Busy);
    }

    #[test]
    fn a_lease_keeps_its_buffer_alive_after_the_pool_is_gone() {
        let pool = pool(2);
        let index = reserved(&pool, WhenBuffersAreTaken::SkipFrame);
        let lease = pool.lend(index).expect("занят");
        drop(pool);
        assert_eq!(lease.buffer(), Some(&u8::try_from(index).expect("номер")));
    }
}
