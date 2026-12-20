//! Сигнал остановки: флаг плюс ожидание «до события или срока».
//!
//! Потоки сервера ждут не `sleep`, а этот сигнал: остановка будит их сразу, а не через срок.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

/// Общий сигнал остановки сервера.
#[derive(Debug, Default)]
pub(crate) struct StopSignal {
    stopping: AtomicBool,
    lock: Mutex<()>,
    wakeup: Condvar,
}

impl StopSignal {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Объявляет остановку и будит всех ожидающих.
    pub(crate) fn request_stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        // Берём замок на время оповещения: ожидающий либо уже видит флаг, либо уже спит на condvar.
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.wakeup.notify_all();
    }

    /// Объявлена ли остановка.
    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Ждёт остановки не дольше `timeout`. Возвращает `true`, если остановка объявлена.
    pub(crate) fn wait(&self, timeout: Duration) -> bool {
        let guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let (_guard, _result) = self
            .wakeup
            .wait_timeout_while(guard, timeout, |_| !self.is_stopping())
            .unwrap_or_else(PoisonError::into_inner);
        self.is_stopping()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn wait_returns_early_when_stop_is_requested() {
        let signal = Arc::new(StopSignal::new());
        let waiter = {
            let signal = Arc::clone(&signal);
            thread::spawn(move || {
                let started = Instant::now();
                let stopping = signal.wait(Duration::from_secs(30));
                (stopping, started.elapsed())
            })
        };
        signal.request_stop();
        let (stopping, waited) = waiter.join().expect("поток ожидания завершился");
        assert!(stopping);
        assert!(
            waited < Duration::from_secs(20),
            "ожидание должно прерваться остановкой, ждали {waited:?}"
        );
    }

    #[test]
    fn wait_times_out_without_stop() {
        let signal = StopSignal::new();
        assert!(!signal.wait(Duration::from_millis(5)));
        assert!(!signal.is_stopping());
    }
}
