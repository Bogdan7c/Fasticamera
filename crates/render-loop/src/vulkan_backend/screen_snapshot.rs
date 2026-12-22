//! Порт снимка экрана бэкенда показа (только ПК, `sim-07`, E154).
//!
//! Две стороны одного общего состояния:
//! * [`ScreenSnapshotPort`] — у того, кто просит снимок (настольная платформа: команда агента, тест, панель).
//!   [`ScreenSnapshotPort::request`] блокирует ЗАПРОСИВШИЙ поток до снимка или до своего срока;
//! * [`ScreenSnapshotHub`] — у бэкенда показа на потоке рендера: перед кадром взводит копию у цели показа,
//!   после кадра забирает готовую и раздаёт ждущим. Поток рендера никогда не ждёт снимок.
//!
//! Порядок «просьба → кадр» строгий: каждый запрос получает кадр, взведённый ПОСЛЕ этого запроса. Поэтому
//! снимок, запрошенный после клика, не покажет экран до клика (тест «клик меняет экран» на этом и держится).
//! Запросы, пришедшие пока копия уже в работе, ждут следующего кадра.
//!
//! Владение. Порт ничего не знает о Vulkan и окне; хаб — о сабмитах (их ведёт цель показа). Хаб живёт в
//! бэкенде показа (переживает пересоздание и смену поверхности); с бэкендом уходит и он — ждущие получают
//! [`ScreenSnapshotError::BackendGone`], а не вечное ожидание.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gpu_vulkan::swapchain::{CaptureArm, DisplayTarget, ScreenCaptureError, ScreenImage};
use shell_contract::turns::Wait;

/// Почему снимка нет. Варианты не сливаются: срок, «не умеет», «сломалось» и «бэкенда нет» вызывающий
/// обрабатывает по-разному (команда агента называет причину).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScreenSnapshotError {
    /// За срок не показан ни один кадр после запроса (поверхности нет, поток рендера стоит, окно свёрнуто).
    #[error("снимок экрана: за {waited:?} не показан ни один кадр после запроса")]
    Timeout {
        /// Сколько ждали.
        waited: Duration,
    },
    /// Цель показа отказала в копии или копия не удалась.
    #[error(transparent)]
    Capture(#[from] ScreenCaptureError),
    /// Бэкенд показа остановлен: снимков больше не будет.
    #[error("снимок экрана: бэкенд показа остановлен")]
    BackendGone,
}

/// Номер запроса снимка: растёт с каждым запросом (сквозной на порт).
type Ticket = u64;

/// Что видят обе стороны.
#[derive(Debug, Default)]
struct HubState {
    /// Последний выданный номер запроса.
    requested: Ticket,
    /// Все запросы с номером ≤ этого получили ответ (`last`).
    answered: Ticket,
    /// Номер запроса, под который взведена копия у цели (`None` — копия не взведена этим хабом).
    armed_for: Option<Ticket>,
    /// Ответ для запросов ≤ `answered`.
    last: Option<Result<Arc<ScreenImage>, ScreenSnapshotError>>,
    /// Бэкенд показа ещё жив.
    backend_gone: bool,
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<HubState>,
    answered: Condvar,
}

impl Shared {
    /// Отравленный замок не прячет состояние: снимок — диагностика, её данные остаются согласованными
    /// (каждая запись — короткое присваивание).
    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Сторона запросов снимка (клонируется, `Send + Sync`).
#[derive(Debug, Clone)]
pub struct ScreenSnapshotPort {
    shared: Arc<Shared>,
}

impl ScreenSnapshotPort {
    /// Снимок экрана: картинка первого кадра, нарисованного после этого запроса, как она ушла на показ.
    /// Блокирует вызывающий поток не дольше `timeout`.
    pub fn request(&self, timeout: Duration) -> Result<Arc<ScreenImage>, ScreenSnapshotError> {
        // Просящий — тоже может быть участником очереди ходов (пошаговый режим): ждёт через `Wait`, предел — по часам
        // водителя. Просящий вне очереди ждёт по-настоящему и водителя не останавливать не должен.
        let wait = Wait::begin_limited(timeout);
        let mut state = self.shared.lock();
        if state.backend_gone {
            return Err(ScreenSnapshotError::BackendGone);
        }
        state.requested += 1;
        let ticket = state.requested;
        loop {
            if state.answered >= ticket {
                return state.last.clone().unwrap_or(Err(ScreenSnapshotError::BackendGone));
            }
            if state.backend_gone {
                return Err(ScreenSnapshotError::BackendGone);
            }
            let left = wait.remaining().unwrap_or_default();
            if left.is_zero() {
                return Err(ScreenSnapshotError::Timeout {
                    waited: timeout.saturating_sub(left),
                });
            }
            state = wait.sleep_at_most(&self.shared.state, &self.shared.answered, state, Some(left));
        }
    }
}

/// Что хаб просит у цели показа: взвести копию и забрать готовую. Реализует [`DisplayTarget`]; шов нужен,
/// чтобы очередь запросов проверялась тестом без GPU.
pub(super) trait CaptureTarget {
    /// Взвести копию ближайшего показанного кадра.
    fn request_capture(&mut self) -> Result<CaptureArm, ScreenCaptureError>;
    /// Готовая копия, если есть (без ожидания GPU).
    fn take_capture(&mut self) -> Option<Result<ScreenImage, ScreenCaptureError>>;
}

impl CaptureTarget for DisplayTarget {
    fn request_capture(&mut self) -> Result<CaptureArm, ScreenCaptureError> {
        self.request_screen_capture()
    }

    fn take_capture(&mut self) -> Option<Result<ScreenImage, ScreenCaptureError>> {
        self.take_screen_capture()
    }
}

/// Сторона потока рендера (живёт в бэкенде показа).
#[derive(Debug, Default)]
pub(super) struct ScreenSnapshotHub {
    shared: Arc<Shared>,
}

impl ScreenSnapshotHub {
    /// Порт для просящих (сколько угодно клонов).
    pub(super) fn port(&self) -> ScreenSnapshotPort {
        ScreenSnapshotPort {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Перед кадром: есть ждущие запросы, а копия не взведена — взвести у цели. Отказ цели отвечает всем
    /// ждущим сразу (ждать кадра бессмысленно: «не умеет» не пройдёт само).
    pub(super) fn before_frame(&self, target: &mut impl CaptureTarget) {
        let mut state = self.shared.lock();
        if state.requested <= state.answered || state.armed_for.is_some() {
            return;
        }
        match target.request_capture() {
            Ok(CaptureArm::Armed) => state.armed_for = Some(state.requested),
            // Копию взвёл кто-то до хаба (или она читается): ответ придёт следующим кадром, взведём тогда.
            Ok(CaptureArm::AlreadyPending) => {}
            Err(error) => {
                let requested = state.requested;
                Self::answer(&mut state, requested, Err(error.into()));
                self.shared.answered.notify_all();
            }
        }
    }

    /// После кадра: копия готова — ответить всем запросам, сделанным до её взвода.
    pub(super) fn after_frame(&self, target: &mut impl CaptureTarget) {
        let mut state = self.shared.lock();
        let Some(armed_for) = state.armed_for else { return };
        let Some(result) = target.take_capture() else { return };
        state.armed_for = None;
        Self::answer(
            &mut state,
            armed_for,
            result.map(Arc::new).map_err(ScreenSnapshotError::from),
        );
        self.shared.answered.notify_all();
    }

    /// Поверхность ушла (окно закрыто, свёрнуто с уничтожением): копия старой цели пропала вместе с ней.
    /// Ждущие остаются ждать кадра новой поверхности (или своего срока).
    pub(super) fn surface_detached(&self) {
        self.shared.lock().armed_for = None;
    }

    fn answer(state: &mut HubState, up_to: Ticket, result: Result<Arc<ScreenImage>, ScreenSnapshotError>) {
        state.answered = state.answered.max(up_to);
        state.last = Some(result);
    }
}

impl Drop for ScreenSnapshotHub {
    fn drop(&mut self) {
        self.shared.lock().backend_gone = true;
        self.shared.answered.notify_all();
    }
}

#[cfg(test)]
#[path = "screen_snapshot_tests.rs"]
mod tests;
