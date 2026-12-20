//! Раздача сцен по сети в исполнителе эффектов (sim-04b): просьба экрана владельцу и факты владельца экрану.
//!
//! Логика связи живёт в `lan_sharing::ScreenSharingLink`; здесь только вызовы из исполнителя. Отдельный файл —
//! `camera_screen_effects.rs` у предела размера.

use camera_screen::{SceneSharingStatus, SceneSharingSwitch, ScreenAction};

use super::{EffectExecutor, LOG_TARGET};
use crate::lan_sharing::{SceneSharingHandle, ScreenSharingLink};

impl EffectExecutor {
    /// Подключает владельца раздачи сцен: нажатия на тумблер уходят ему, его факты — экрану этого исполнителя.
    #[must_use]
    pub fn with_scene_sharing(mut self, handle: SceneSharingHandle) -> Self {
        self.scene_sharing = Some(ScreenSharingLink::new(handle));
        self
    }

    /// Просьба экрана включить или выключить раздачу. Нет владельца (сборка без каталога сцен) — экрану сразу
    /// `Failed`: тумблер не должен остаться «запускается» навсегда.
    pub(super) fn request_scene_sharing(&mut self, requested: SceneSharingSwitch) -> Option<ScreenAction> {
        match &mut self.scene_sharing {
            Some(link) => {
                link.request(requested);
                None
            }
            None => {
                tracing::warn!(target: LOG_TARGET, ?requested, "раздача сцен запрошена, но каталога сцен в сборке нет");
                Some(ScreenAction::SceneSharingStatusChanged(SceneSharingStatus::Failed))
            }
        }
    }

    /// Включена ли раздача (намерение человека): от неё зависит значок «Debug» на экране камеры.
    pub(super) fn scene_sharing_is_on(&self) -> bool {
        self.scene_sharing.as_ref().is_some_and(ScreenSharingLink::is_on)
    }

    /// Каждый кадр: что нового экрану от владельца раздачи.
    pub(super) fn poll_scene_sharing(&mut self) -> Vec<ScreenAction> {
        self.scene_sharing
            .as_mut()
            .map(ScreenSharingLink::poll)
            .unwrap_or_default()
    }
}
