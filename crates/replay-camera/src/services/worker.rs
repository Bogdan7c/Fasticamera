//! Останавливаемый поток служб и насос датчика, который можно прокачать и не из своего потока.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Шаг датчика «отдай всё наступившее»: его зовёт поток службы, а после прыжка часов — и поток подачи кадров.
pub(crate) struct SensorPump {
    step: Mutex<Box<dyn FnMut() + Send>>,
}

impl std::fmt::Debug for SensorPump {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SensorPump").finish_non_exhaustive()
    }
}

impl SensorPump {
    pub(super) fn new(step: impl FnMut() + Send + 'static) -> Arc<Self> {
        Arc::new(Self {
            step: Mutex::new(Box::new(step)),
        })
    }

    pub(crate) fn run(&self) {
        // Замок сериализует два вызывающих потока: курсор дорожки у шага один.
        (self.step.lock().unwrap_or_else(PoisonError::into_inner))();
    }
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
