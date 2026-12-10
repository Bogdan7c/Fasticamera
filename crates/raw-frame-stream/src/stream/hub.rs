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
    /// Слушатель прихода кадров в очередь видоискателя (поток рендера: пробуждение по приходу кадра). Хаб ничего не
    /// знает о том, кто слушает и что делает с уведомлением; вызывается вне замка хаба.
    arrival_listener: Mutex<Option<Arc<dyn FrameArrivalListener>>>,
    pub(super) accounting: Arc<StreamAccounting>,
}

/// Кому сообщать, что в очередь видоискателя принят новый кадр. Вызывается из потока камеры (колбэк NDK): реализация
/// обязана быть короткой и не блокироваться (например, выставить флаг и разбудить поток).
pub trait FrameArrivalListener: Send + Sync {
    /// В очередь видоискателя принят хотя бы один кадр с прошлого вызова.
    fn frame_arrived(&self);
}

impl StreamHub {
    pub(super) fn new(config: RawFrameStreamConfig) -> Self {
        let accounting = Arc::new(StreamAccounting::default());
        Self {
            state: Mutex::new(HubState::new(config, Arc::clone(&accounting))),
            lossless_wakeup: Condvar::new(),
            arrival_listener: Mutex::new(None),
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
        let (outcome, wake_waiters, frame_arrived) = {
            let mut state = self.lock();
            let outcome = operation(&mut state, &mut deferred);
            (
                outcome,
                state.lossless.take_wakeup_request(),
                state.viewfinder.take_arrival_notice(),
            )
        };
        deferred.finish();
        if wake_waiters {
            self.lossless_wakeup.notify_all();
        }
        if frame_arrived {
            self.announce_arrival();
        }
        outcome
    }

    /// Ставит (или снимает, `None`) слушателя прихода кадров.
    pub(super) fn set_arrival_listener(&self, listener: Option<Arc<dyn FrameArrivalListener>>) {
        *self.arrival_listener.lock().unwrap_or_else(PoisonError::into_inner) = listener;
    }

    /// Сообщает слушателю о приходе кадра. Замок слушателя держится только на время копирования ссылки.
    fn announce_arrival(&self) {
        let listener = self
            .arrival_listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(listener) = listener {
            listener.frame_arrived();
        }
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
