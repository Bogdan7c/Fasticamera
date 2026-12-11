//! Работы шагов видео для подсказки системе (ADPF, пакет P7 сессии video 11a): выдача потоку рендера.
//!
//! Отдельный модуль, чтобы не раздувать `vulkan_backend.rs` и `session.rs` (они у предела размера): здесь только
//! переход от бэкенда через показ к сессии камеры, собственных решений нет (журнал и склейка фактов шага — у
//! `CameraSession`).

use super::{AttachedDisplay, Painter};
use crate::backend::VideoStepWork;
use crate::vulkan_backend::VulkanDisplayBackend;

impl AttachedDisplay {
    /// Работы шагов видео, собранные сессией камеры с прошлого вызова (тестовый паттерн шагов не знает — пусто).
    fn drain_video_step_works(&mut self) -> Vec<VideoStepWork> {
        match self.chain.as_mut().map(|chain| &mut chain.painter) {
            Some(Painter::Camera { session, .. }) => session.drain_video_step_works(),
            _ => Vec::new(),
        }
    }
}

impl VulkanDisplayBackend {
    /// Работы шагов видео подключённого показа; без показа (surface не присоединена) — пусто.
    pub(in crate::vulkan_backend) fn drain_attached_video_step_works(&mut self) -> Vec<VideoStepWork> {
        self.attached
            .as_mut()
            .map_or_else(Vec::new, AttachedDisplay::drain_video_step_works)
    }
}
