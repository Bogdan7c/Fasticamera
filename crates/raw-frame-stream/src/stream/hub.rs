//! Хаб потока: один замок на всё состояние и общие счётчики.
//!
//! # Порядок замков
//! `StreamHub::state` (хаб) → `SharedFrame::state` (внутри `RawFrameLease::share`).
//! Обратного порядка нет: лизинг при возврате хаб не трогает. Замок камеры (`AImageReader`)
//! под замком хаба не берётся никогда: возвраты производителю копятся в [`Deferred`]
//! и выполняются после отпускания замка хаба. Так же устроен журнал («чёрный ящик»): записи собираются под
//! замком в `Deferred`, а отдаются приёмнику после него, на том же потоке (`journal.rs`).

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use frame_journal::JournalSink;

use super::deferred::Deferred;
use super::journal::{JournalAttachment, JournalPort};
use super::state::HubState;
use crate::config::RawFrameStreamConfig;
use crate::counters::StreamAccounting;
use crate::lock_timing::LockRole;

pub(super) struct StreamHub {
    state: Mutex<HubState>,
    /// Будит `LosslessFrames::wait_next`: кадр поставлен в очередь, поток прерван, приём остановлен.
    lossless_wakeup: Condvar,
    /// Слушатель прихода кадров в очередь видоискателя (поток рендера: пробуждение по приходу кадра). Хаб ничего не
    /// знает о том, кто слушает и что делает с уведомлением; вызывается вне замка хаба.
    arrival_listener: Mutex<Option<Arc<dyn FrameArrivalListener>>>,
    /// Приёмник журнала («чёрный ящик»); пуст, пока приложение его не подключило. Читается без замка.
    journal: JournalPort,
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
            journal: JournalPort::default(),
            accounting,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        // Под замком нет многошаговых «полусостояний», опасных после паники в чужом потоке:
        // продолжаем с тем, что есть, а не роняем камеру.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Выполняет `operation` под замком, а накопленные возвраты — уже без него. Проход считается замером роли
    /// [`LockRole::Consumers`] (рендер, рекордер, управление); путь потока камеры — [`Self::with_camera_state`].
    pub(super) fn with_state<R>(&self, operation: impl FnOnce(&mut HubState, &mut Deferred) -> R) -> R {
        self.run_locked(LockRole::Consumers, operation)
    }

    /// То же, что [`Self::with_state`], но для горячего пути потока камеры (`offer_frame`, `offer_capture_result`):
    /// ожидание и удержание замка пишутся в отдельный замер, чтобы по нему было видно цену рекордера для камеры.
    pub(super) fn with_camera_state<R>(&self, operation: impl FnOnce(&mut HubState, &mut Deferred) -> R) -> R {
        self.run_locked(LockRole::CameraFrames, operation)
    }

    fn run_locked<R>(&self, role: LockRole, operation: impl FnOnce(&mut HubState, &mut Deferred) -> R) -> R {
        let mut deferred = Deferred::collecting_journal(self.journal.collection());
        let wait_started = Instant::now();
        let (outcome, wake_waiters, frame_arrived, wait, hold) = {
            let mut state = self.lock();
            let lock_acquired = Instant::now();
            let outcome = operation(&mut state, &mut deferred);
            let wake_waiters = state.lossless.take_wakeup_request();
            let frame_arrived = state.viewfinder.take_arrival_notice();
            // Удержание считается до отпускания замка, а запись счётчика — уже после него: замер не удлиняет замок.
            let hold = lock_acquired.elapsed();
            (
                outcome,
                wake_waiters,
                frame_arrived,
                lock_acquired.saturating_duration_since(wait_started),
                hold,
            )
        };
        self.accounting.hub_lock.record(role, wait, hold);
        // Журнал — до возвратов камере: метка времени записи ближе к моменту публикации. Замок хаба уже отпущен.
        if let Some(sink) = self.journal.sink() {
            deferred.emit_journal(sink);
        }
        deferred.finish();
        if wake_waiters {
            self.lossless_wakeup.notify_all();
        }
        if frame_arrived {
            self.announce_arrival();
        }
        outcome
    }

    /// Подключает приёмник журнала (разово, см. [`JournalAttachment`]).
    pub(super) fn attach_journal(&self, sink: JournalSink) -> JournalAttachment {
        self.journal.attach(sink)
    }

    /// Свободен ли замок хаба прямо сейчас (для теста: запись журнала не должна отдаваться под замком).
    #[cfg(test)]
    pub(super) fn state_lock_is_free(&self) -> bool {
        self.state.try_lock().is_ok()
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
        let wait_started = Instant::now();
        let mut state = self.lock();
        // Замеряется только первый захват и первая попытка — это проход роли `Consumers`. Повторные круги цикла
        // спят на `Condvar` с отпущенным замком: сон «ожиданием замка» и «удержанием» считать нельзя.
        let lock_acquired = Instant::now();
        let first_attempt = attempt(&mut state);
        self.accounting.hub_lock.record(
            LockRole::Consumers,
            lock_acquired.saturating_duration_since(wait_started),
            lock_acquired.elapsed(),
        );
        if let Some(found) = first_attempt {
            return Some(found);
        }
        loop {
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
            if let Some(found) = attempt(&mut state) {
                return Some(found);
            }
        }
    }
}
