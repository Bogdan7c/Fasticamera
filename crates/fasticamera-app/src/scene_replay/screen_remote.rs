//! Доступ к установленному экрану камеры из другого потока: писатель его входа, доска отчёта и состояние службы видео.
//!
//! Экран принадлежит маршрутизатору событий; он кладёт сюда ручки при установке и забирает при снятии. Отдаётся
//! только то, что и так потокобезопасно и не ждёт: ограниченный канал входа и снимки.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::camera_screen_input::ScreenInputInjector;
use crate::camera_screen_source::ScreenBoard;
use crate::video_control::VideoStateProbe;

/// Ручки установленного экрана.
#[derive(Clone)]
pub(crate) struct ScreenHandle {
    pub(crate) injector: ScreenInputInjector,
    pub(crate) board: Arc<ScreenBoard>,
    /// `None` — службы видеозаписи в сборке нет.
    pub(crate) video: Option<VideoStateProbe>,
}

/// Общая ячейка «экран сейчас».
#[derive(Clone, Default)]
pub(crate) struct ScreenRemote {
    current: Arc<Mutex<Option<ScreenHandle>>>,
}

impl ScreenRemote {
    pub(crate) fn publish(&self, handle: ScreenHandle) {
        *self.lock() = Some(handle);
    }

    pub(crate) fn withdraw(&self) {
        *self.lock() = None;
    }

    /// `None` — экрана нет (ещё не поставлен или снят).
    pub(crate) fn screen(&self) -> Option<ScreenHandle> {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Option<ScreenHandle>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
