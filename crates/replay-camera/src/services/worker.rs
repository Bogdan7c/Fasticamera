//! Часы ПК и останавливаемый поток — общие для всех служб.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Сейчас по `CLOCK_BOOTTIME` ПК, нс: та же шкала, что `Leg::pc_start_ns`.
pub fn boottime_now_ns() -> i64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` — действительная переменная на стеке, `CLOCK_BOOTTIME` есть на любом Linux.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut now) };
    // Отказ возможен только при неверных аргументах; ноль здесь остановил бы показ, а не исказил его молча.
    debug_assert_eq!(status, 0, "clock_gettime(CLOCK_BOOTTIME)");
    now.tv_sec.saturating_mul(1_000_000_000).saturating_add(now.tv_nsec)
}

/// Просьба остановиться: поток ждёт следующего шага на ней и просыпается сразу.
#[derive(Debug, Default)]
pub(super) struct StopSignal {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl StopSignal {
    /// Ждёт `timeout` или просьбу остановиться; `true` — пора выходить.
    pub(super) fn wait(&self, timeout: Duration) -> bool {
        let stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        let (stopped, _timed_out) = self
            .wake
            .wait_timeout_while(stopped, timeout, |stopped| !*stopped)
            .unwrap_or_else(PoisonError::into_inner);
        *stopped
    }

    fn stop(&self) {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.wake.notify_all();
    }
}

/// Поток службы. Сброс просит остановиться и дожидается выхода.
#[derive(Debug)]
pub(super) struct Worker {
    stop: Arc<StopSignal>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    /// Запускает поток, который зовёт `step` каждые `tick`, пока его не остановят.
    pub(super) fn spawn(name: &str, tick: Duration, mut step: impl FnMut() + Send + 'static) -> std::io::Result<Self> {
        let stop = Arc::new(StopSignal::default());
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new().name(name.to_owned()).spawn(move || {
            loop {
                step();
                if thread_stop.wait(tick) {
                    break;
                }
            }
        })?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
        {
            tracing::error!("поток службы симулятора завершился паникой");
        }
    }
}
