//! Служебный ожидатель завершения работы GPU: будит поток рендера СОБЫТИЕМ вместо опроса по таймеру.
//!
//! # Зачем
//! Видеопуть отдаёт кадр кодеру, когда GPU закончил шаг. Раньше, пока работа была в полёте, поток просыпался каждую
//! миллисекунду и опрашивал fence'ы: на 60 к/с это ~1000 пробуждений в секунду впустую (CPU и батарея на телефоне,
//! который и так греется). Теперь каждый сабмит, чьё завершение нужно заметить, сигналит значение общего
//! timeline-семафора, а этот ожидатель (отдельный поток) блокируется в `vkWaitSemaphores` и по достижении значения
//! вызывает `on_completed` — тот будит поток рендера. Событий не больше, чем сабмитов.
//!
//! # Почему timeline-семафор, а не fence (выбор и причина)
//! * Fence слота сбрасывается (`vkResetFences`) при повторном сабмите слота, а `vkResetFences` требует внешней
//!   синхронизации с `vkWaitForFences` на том же fence: ожидатель мог бы висеть на fence, который поток рендера уже
//!   сбросил, или мешать его уничтожению. Протокол «не сбрасывать, пока ждут» связал бы ожидатель с каждым слотом.
//! * Экспорт fence в `sync_fd` (`VK_KHR_external_fence_fd`) для fence слота невозможен без пересоздания fence'ов как
//!   экспортируемых, а экспорт `SYNC_FD` по спецификации сбрасывает fence: слоты потеряли бы опрос `vkGetFenceStatus`,
//!   на котором держится учёт свободных слотов.
//! * Timeline-семафор (`timelineSemaphore` включён контекстом обязательно) не сбрасывается и не требует внешней
//!   синхронизации для параллельных `vkWaitSemaphores`/`vkGetSemaphoreCounterValue`; значения монотонны, значит
//!   «завершён сабмит N» — это «счётчик >= N», без гонки со слотами.
//!
//! # Протокол
//! 1. Поток рендера берёт [`GpuCompletionWatch::next_value`], добавляет в сабмит `signal_timeline(timeline(), value)`;
//! 2. сабмит принят — [`GpuCompletionWatch::note_submitted`] (при отказе сабмита `QueueSubmission` сам откатывает
//!    резерв значения, ожидателю ничего не сообщается);
//! 3. ожидатель ждёт значение `ожидавшееся + 1`, достигнув — будит поток и берёт текущий счётчик (несколько готовых
//!    сабмитов дают одно пробуждение); срок каждого ожидания 20 мс нужен только чтобы видеть остановку.
//!
//! # Время жизни
//! Ожидатель владеет потоком и клоном `Arc<TimelineSemaphore>`; `Drop` останавливает поток и дожидается его: семафор
//! не уничтожается, пока на нём ждут, а `Drop` дожидается и отправленных сабмитов с сигналом на нём (не дождался —
//! семафор утекает, см. `drain_pending_signals`). Отказ `vkWaitSemaphores` (потеря устройства) завершает поток и виден через
//! [`GpuCompletionWatch::health`]: вызывающий возвращается к запасному опросу (и пишет причину один раз).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::timeline::{TimelineSemaphore, TimelineWait};
use crate::context::GpuContext;
use crate::error::GpuError;

/// Как часто спящий в `vkWaitSemaphores` ожидатель проверяет остановку.
const STOP_CHECK_PERIOD: Duration = Duration::from_millis(20);

/// Состояние ожидателя.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionWatchHealth {
    /// Поток работает: завершения придут событиями.
    Running,
    /// Поток остановился из-за ошибки: событий больше не будет, нужен запасной опрос.
    Failed {
        /// Причина (шаг Vulkan и код).
        reason: String,
    },
}

/// Общее состояние ожидателя и его потока.
struct Shared {
    /// Наибольшее значение, сабмит которого принят (под замком: условие для `wakeup`).
    latest_submitted: Mutex<u64>,
    wakeup: Condvar,
    stop: AtomicBool,
    failure: Mutex<Option<String>>,
}

/// Ожидатель завершений GPU (см. модуль).
pub struct GpuCompletionWatch {
    timeline: Arc<TimelineSemaphore>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Сколько `Drop` ждёт конца уже отправленных сабмитов, прежде чем решить, что семафор уничтожать нельзя.
    drain_timeout: Duration,
}

impl std::fmt::Debug for GpuCompletionWatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "GpuCompletionWatch({:?})", self.health())
    }
}

impl GpuCompletionWatch {
    /// Создаёт семафор и запускает поток-ожидатель. `on_completed` вызывается с этого потока, должен быть дешёвым и
    /// не блокироваться (будит поток рендера).
    pub fn spawn(context: &GpuContext, on_completed: impl Fn() + Send + Sync + 'static) -> Result<Self, GpuError> {
        let timeline = Arc::new(TimelineSemaphore::new(context, 0)?);
        let shared = Arc::new(Shared {
            latest_submitted: Mutex::new(0),
            wakeup: Condvar::new(),
            stop: AtomicBool::new(false),
            failure: Mutex::new(None),
        });
        let thread = {
            let timeline = Arc::clone(&timeline);
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("fasticamera-gpu-done".to_owned())
                .spawn(move || watch_loop(&timeline, &shared, &on_completed))
                .map_err(|error| GpuError::InvalidState {
                    what: format!("не удалось запустить поток ожидания GPU: {error}"),
                })?
        };
        Ok(Self {
            timeline,
            shared,
            thread: Some(thread),
            drain_timeout: context.submit_wait_timeout(),
        })
    }

    /// Семафор для `QueueSubmission::signal_timeline`.
    pub fn timeline(&self) -> &TimelineSemaphore {
        &self.timeline
    }

    /// Значение, которое сигналит следующий сабмит (строго больше отправленных).
    pub fn next_value(&self) -> u64 {
        self.timeline.last_submitted_value() + 1
    }

    /// Сабмит со значением `value` принят очередью: ожидатель начнёт ждать его завершения.
    pub fn note_submitted(&self, value: u64) {
        let mut latest = self
            .shared
            .latest_submitted
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if value > *latest {
            *latest = value;
            self.shared.wakeup.notify_all();
        }
    }

    /// Жив ли ожидатель.
    pub fn health(&self) -> CompletionWatchHealth {
        let failure = self.shared.failure.lock().unwrap_or_else(PoisonError::into_inner);
        match failure.as_ref() {
            Some(reason) => CompletionWatchHealth::Failed { reason: reason.clone() },
            None => CompletionWatchHealth::Running,
        }
    }
}

impl Drop for GpuCompletionWatch {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wakeup.notify_all();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!(target: "fasticamera::gpu::sync", "поток ожидания GPU завершился паникой");
        }
        self.drain_pending_signals();
    }
}

impl GpuCompletionWatch {
    /// Перед уничтожением семафора дожидается конца уже отправленных сабмитов, которые на нём сигналят: уничтожать
    /// семафор, пока на GPU висит его сигнал, нельзя. В норме GPU к этому моменту свободен и ожидание мгновенно. Не
    /// дождались за срок контекста (GPU завис) — семафор намеренно утекает (как пул команд при таймауте разовой
    /// отправки), а не уничтожается под работающим GPU; утечка видна в журнале.
    fn drain_pending_signals(&self) {
        let last_submitted = self.timeline.last_submitted_value();
        match self.timeline.wait_cpu(last_submitted, self.drain_timeout) {
            Ok(TimelineWait::Reached) => {}
            Ok(TimelineWait::TimedOut) | Err(_) => {
                tracing::error!(
                    target: "fasticamera::gpu::sync",
                    last_submitted,
                    "GPU не закончил сабмиты с сигналом ожидателя за срок: семафор оставлен утечкой, а не уничтожен"
                );
                std::mem::forget(Arc::clone(&self.timeline));
            }
        }
    }
}

/// Тело потока: ждёт сабмиты по одному и сообщает о каждом завершении.
fn watch_loop(timeline: &TimelineSemaphore, shared: &Shared, on_completed: &(impl Fn() + ?Sized)) {
    let mut waited: u64 = 0;
    loop {
        // Спим, пока нет сабмита, значение которого больше уже учтённого.
        {
            let mut latest = shared.latest_submitted.lock().unwrap_or_else(PoisonError::into_inner);
            while *latest <= waited && !shared.stop.load(Ordering::Acquire) {
                latest = shared.wakeup.wait(latest).unwrap_or_else(PoisonError::into_inner);
            }
        }
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        match timeline.wait_cpu(waited + 1, STOP_CHECK_PERIOD) {
            Ok(TimelineWait::Reached) => {
                // Всё, что завершилось к этому моменту, считаем одним событием.
                waited = match timeline.completed_value() {
                    Ok(completed) => completed.max(waited + 1),
                    Err(error) => {
                        record_failure(shared, &error);
                        return;
                    }
                };
                on_completed();
            }
            Ok(TimelineWait::TimedOut) => {}
            Err(error) => {
                record_failure(shared, &error);
                return;
            }
        }
    }
}

fn record_failure(shared: &Shared, error: &GpuError) {
    tracing::error!(
        target: "fasticamera::gpu::sync",
        %error,
        "ожидание завершения GPU остановлено: поток рендера вернётся к опросу по таймеру"
    );
    *shared.failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error.to_string());
}
