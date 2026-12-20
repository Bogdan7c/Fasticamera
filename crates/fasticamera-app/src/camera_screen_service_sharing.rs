//! Раздача сцен по сети на границе [`CameraScreenService`] (sim-04b): владелец раздачи подключается один раз на
//! процесс, а жизненный цикл приложения (пауза, возврат) доходит до него здесь.

use super::CameraScreenService;
use crate::lan_sharing::SceneSharingHandle;

impl CameraScreenService {
    /// Подключает владельца раздачи: каждый экран, который сервис поставит, получит связь с ним.
    #[must_use]
    pub fn with_scene_sharing(mut self, handle: SceneSharingHandle) -> Self {
        self.scene_sharing = Some(handle);
        self
    }

    /// Подключает владельца к уже собранному сервису (маршрутизатор получает его после сборки).
    pub(crate) fn set_scene_sharing(&mut self, handle: SceneSharingHandle) {
        self.scene_sharing = Some(handle);
    }

    /// Приложение ушло с экрана: порт раздачи закрывается ДО заморозки процесса (ожидание ограничено).
    pub(super) fn pause_scene_sharing(&self) {
        if let Some(handle) = &self.scene_sharing {
            handle.app_paused();
        }
    }

    /// Приложение вернулось: раздача, если она включена, открывается снова (без ожидания).
    pub(super) fn resume_scene_sharing(&self) {
        if let Some(handle) = &self.scene_sharing {
            handle.app_resumed();
        }
    }

    /// Срез раздачи для журнала «чёрный ящик» (выключена, если владельца нет).
    pub fn scene_sharing_telemetry(&self) -> crate::lan_sharing::SharingTelemetry {
        self.scene_sharing
            .as_ref()
            .map_or(crate::lan_sharing::SharingTelemetry::OFF, SceneSharingHandle::telemetry)
    }
}
