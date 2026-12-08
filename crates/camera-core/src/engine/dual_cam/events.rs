//! События бэкенда для вторичной камеры в режиме `Dual-Cam`.

use camera_contract::dual_cam::DualCamPhase;

use super::super::CameraEngine;
use crate::backend::{DeviceErrorKind, DeviceGeneration, SessionGeneration};

impl CameraEngine {
    /// Принадлежит ли `generation` текущему устройству вторичной камеры.
    pub(in crate::engine) fn is_secondary_device(&self, generation: DeviceGeneration) -> bool {
        self.dual_cam
            .device
            .as_ref()
            .is_some_and(|device| device.generation == generation)
    }

    /// Принадлежит ли `generation` текущей сессии вторичной камеры.
    pub(in crate::engine) fn is_secondary_session(&self, generation: SessionGeneration) -> bool {
        self.dual_cam
            .session
            .as_ref()
            .is_some_and(|session| session.live.generation == generation)
    }

    /// Вторичная камера отключена платформой / вытеснена.
    pub(in crate::engine) fn on_secondary_device_disconnected(&mut self) {
        self.fail_secondary("вторичная камера отключена или вытеснена");
    }

    /// Вторичная камера получила ошибку устройства.
    pub(in crate::engine) fn on_secondary_device_error(&mut self, error: DeviceErrorKind) {
        self.fail_secondary(format!("ошибка вторичного устройства: {error:?}"));
    }

    /// Платформа закрыла сессию вторичной камеры.
    pub(in crate::engine) fn on_secondary_session_closed(&mut self) {
        self.fail_secondary("сессия вторичной камеры закрыта платформой");
    }

    /// Пришёл первый результат кадра вторичной камеры (`BackendEvent::SecondaryStreaming`).
    pub(in crate::engine) fn on_secondary_streaming(&mut self, session: SessionGeneration) -> bool {
        let Some(active) = self.dual_cam.session.as_mut() else {
            return false;
        };
        if active.live.generation != session {
            return false;
        }
        active.streaming_announced = true;
        self.dual_cam.phase = DualCamPhase::Streaming;
        true
    }
}
