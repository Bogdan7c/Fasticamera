//! Хаб потока: один замок на всё состояние и общие счётчики.
//!
//! # Порядок замков
//! `StreamHub::state` (хаб) → `SharedFrame::state` (внутри `RawFrameLease::share`).
//! Обратного порядка нет: лизинг при возврате хаб не трогает. Замок камеры (`AImageReader`)
//! под замком хаба не берётся никогда: возвраты производителю копятся в [`Deferred`]
//! и выполняются после отпускания замка хаба.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::deferred::Deferred;
use super::state::HubState;
use crate::config::RawFrameStreamConfig;
use crate::counters::StreamAccounting;

pub(super) struct StreamHub {
    state: Mutex<HubState>,
    /// Будит `LosslessFrames::wait_next`: кадр поставлен в очередь, поток прерван, приём остановлен.
    lossless_wakeup: Condvar,
    pub(super) accounting: Arc<StreamAccounting>,
}

impl StreamHub {
    pub(super) fn new(config: RawFrameStreamConfig) -> Self {
        let accounting = Arc::new(StreamAccounting::default());
        Self {
            state: Mutex::new(HubState::new(config, Arc::clone(&accounting))),
            lossless_wakeup: Condvar::new(),
            accounting,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        // Под замком нет многошаговых «полусостояний», опасных после паники в чужом потоке:
        // продолжаем с тем, что есть, а не роняем камеру.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Выполняет `operation` под замком, а накопленные возвраты — уже без него.
    pub(super) fn with_state<R>(&self, operation: impl FnOnce(&mut HubState, &mut Deferred) -> R) -> R {
        let mut deferred = Deferred::default();
        let (outcome, wake_waiters) = {
            let mut state = self.lock();
            let outcome = operation(&mut state, &mut deferred);
            (outcome, state.lossless.take_wakeup_request())
        };
        deferred.finish();
        if wake_waiters {
            self.lossless_wakeup.notify_all();
        }
        outcome
    }

    /// Ждёт, пока `attempt` под замком не вернёт `Some`, но не дольше `timeout`; `None` — время вышло.
    ///
    /// Замок хаба на время сна отпущен (`Condvar`). `attempt` ничего не откладывает на возврат
    /// камере (только забирает готовое), поэтому `Deferred` здесь не нужен.
    pub(super) fn wait_for<R>(
        &self,
        timeout: Duration,
        mut attempt: impl FnMut(&mut HubState) -> Option<R>,
    ) -> Option<R> {
        // Слишком большой `timeout` не помещается в `Instant`: тогда ждём без срока.
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self.lock();
        loop {
            if let Some(found) = attempt(&mut state) {
                return Some(found);
            }
            let remaining = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => Duration::from_secs(3600),
            };
            if remaining.is_zero() {
                return None;
            }
            // Ложные пробуждения и таймаут разбирает следующий круг цикла по `deadline`.
            state = self
                .lossless_wakeup
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}
