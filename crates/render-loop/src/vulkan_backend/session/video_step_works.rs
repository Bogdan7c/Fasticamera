//! Работы шагов видео для подсказки системе (ADPF, пакет P7 сессии video 11a): выдача потоку рендера.
//!
//! Отдельный модуль, чтобы не раздувать `vulkan_backend.rs` и `session.rs` (они у предела размера): здесь только
//! переход от бэкенда через показ к сессии камеры, собственных решений нет (журнал и склейка фактов шага — у
//! `CameraSession`).

use super::{AttachedDisplay, Painter};
use crate::backend::{VideoStepHintReport, VideoStepHintReporting, VideoStepWork};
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

impl AttachedDisplay {
    /// Нужны ли сессии камеры отчёты подсказки: только пока включён слой «Скорость и кодер» журнала.
    fn video_step_hint_reporting(&self) -> VideoStepHintReporting {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(Painter::Camera { session, .. }) => session.video_step_hint_reporting(),
            _ => VideoStepHintReporting::NotWanted,
        }
    }

    /// Отчёты подсказки системе — в журнал сессии камеры (тестовый паттерн шагов не знает — отчёты не нужны).
    fn note_video_step_hints(&self, reports: &[VideoStepHintReport]) {
        if let Some(Painter::Camera { session, .. }) = self.chain.as_ref().map(|chain| &chain.painter) {
            session.note_video_step_hints(reports);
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

impl VulkanDisplayBackend {
    /// Нужны ли показу отчёты подсказки (без показа — нет).
    pub(in crate::vulkan_backend) fn attached_video_step_hint_reporting(&self) -> VideoStepHintReporting {
        self.attached.as_ref().map_or(
            VideoStepHintReporting::NotWanted,
            AttachedDisplay::video_step_hint_reporting,
        )
    }

    /// Отчёты о том, что поток рендера реально отправил системе подсказкой, — в журнал показа; без показа
    /// (surface не присоединена) отчёты не нужны.
    pub(in crate::vulkan_backend) fn note_attached_video_step_hints(&mut self, reports: &[VideoStepHintReport]) {
        if let Some(display) = self.attached.as_ref() {
            display.note_video_step_hints(reports);
        }
    }
}
