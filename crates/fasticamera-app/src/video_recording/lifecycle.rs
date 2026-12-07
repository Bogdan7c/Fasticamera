//! Сигнал прерывания и аварийного сохранения активной видеозаписи (`A2` / `VD2`).
//!
//! `EventRouter` держит клон [`VideoInterruptSignal`] и при получении `ShellEvent::Paused`
//! или критического теплового статуса выставляет причину остановки. Оркестратор записи
//! немедленно финализирует `.mp4` (`moov` + публикация) до снятия `ForegroundService`.

use std::sync::{Arc, Mutex, PoisonError};

use video_contract::VideoStopReason;

/// Потокобезопасный сигнал прерывания активной видеозаписи.
#[derive(Debug, Clone, Default)]
pub struct VideoInterruptSignal {
    reason: Arc<Mutex<Option<VideoStopReason>>>,
}

impl VideoInterruptSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Фиксирует первую причину прерывания (повторный вызов не затирает исходную).
    pub fn request_stop(&self, reason: VideoStopReason) {
        let mut guard = self.reason.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(reason);
        }
    }

    /// Забирает накопленную причину прерывания.
    pub fn take(&self) -> Option<VideoStopReason> {
        self.reason.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Сбрасывает старый сигнал перед новой сессией записи.
    pub fn clear(&self) {
        *self.reason.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}
