//! Кадр экрана и журнал «чёрного ящика»: передача мест рождения (кадр экрана) в запись `screen_tick` и разбор
//! реальных времён показа (`screen_presented`).
//!
//! Журнал живёт в статистике видоискателя внутри сессии камеры; тестовый паттерн без камеры записей не даёт.
//! Вынесено из `session.rs` (предел размера модуля); `drain_past_presentations` переехал сюда без изменения
//! поведения: время показа отдаётся в журнал ДО сопоставления с кадром потока, потому что журналу нужен каждый
//! показ, о котором система сообщила, а не только те, чьи номера ещё в истории.

use super::{AttachedDisplay, LOG_TARGET, Painter};
use crate::backend::{PastPresentation, PresentOutcome};
use crate::vulkan_backend::camera::CameraSession;
use crate::vulkan_backend::camera::journal::screen::TickCause;

impl AttachedDisplay {
    /// Сессия камеры, если показывается камера (владелец журнала).
    fn camera_session_mut(&mut self) -> Option<&mut CameraSession> {
        match self.chain.as_mut().map(|chain| &mut chain.painter) {
            Some(Painter::Camera { session, .. }) => Some(session),
            _ => None,
        }
    }

    /// Кадр экрана пропущен по названной причине: запоминается до записи тика.
    pub(super) fn journal_tick_cause(&mut self, cause: TickCause) {
        if let Some(session) = self.camera_session_mut() {
            session.journal_note_tick_cause(cause);
        }
    }

    /// Тик закончен: запись `screen_tick` по исходу и собранным фактам (вызывается обёрткой тика на КАЖДЫЙ тик).
    pub(super) fn journal_screen_tick(&mut self, tick: u64, outcome: &PresentOutcome) {
        if let Some(session) = self.camera_session_mut() {
            session.journal_emit_screen_tick(tick, outcome);
        }
    }

    /// Вычерпывает реальные времена показа и привязывает их к кадрам потока.
    pub(in crate::vulkan_backend) fn drain_past_presentations(&mut self) -> Vec<PastPresentation> {
        let Some(chain) = self.chain.as_ref() else {
            return Vec::new();
        };
        let drained = match chain.target.drain_past_presentations() {
            Ok(drained) => drained,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "не удалось вычерпать времена показа");
                return Vec::new();
            }
        };
        if let Some(Painter::Camera { session, .. }) = self.chain.as_ref().map(|chain| &chain.painter) {
            for past in &drained {
                session.journal_emit_screen_presented(past);
            }
        }
        drained
            .into_iter()
            .filter_map(|past| {
                let frame_index = self.present_history.resolve(past.present_id)?;
                Some(PastPresentation {
                    present_id: past.present_id,
                    frame_index,
                    actual_present: past.actual,
                })
            })
            .collect()
    }
}
