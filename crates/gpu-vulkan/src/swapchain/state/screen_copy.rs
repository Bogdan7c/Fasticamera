//! Снимок экрана в состоянии цели показа (только ПК, `sim-07`, E154): взвод, запись копии в кадр, выдача.
//!
//! Логика копии и перевода пикселей — в [`super::super::screen_capture`]; здесь только то, что требует полей
//! состояния цели: план swapchain, контекст и кольцо кадров (fence слота).

use super::TargetState;
use crate::swapchain::frame::DisplayFrame;
use crate::swapchain::screen_capture::{CaptureArm, ScreenCaptureError, ScreenImage};

impl TargetState {
    /// Взводит снимок ближайшего показанного кадра (см. [`crate::swapchain::DisplayTarget::request_screen_capture`]).
    pub(in crate::swapchain) fn arm_screen_capture(&mut self) -> Result<CaptureArm, ScreenCaptureError> {
        let plan = *self.resources.plan();
        self.screen_capture.arm(&plan)
    }

    /// Готовый снимок, если копия записана и GPU закончил её сабмит; без ожидания.
    pub(in crate::swapchain) fn take_screen_capture(&mut self) -> Option<Result<ScreenImage, ScreenCaptureError>> {
        let ring = &self.ring;
        self.screen_capture.take_finished(|slot| ring.is_slot_finished(slot))
    }

    /// Завершает запись кадра переходом в показ; если снимок взведён — с копией картинки для него.
    /// Отказ подготовить копию не роняет кадр: кадр уходит как обычно, причина — в журнал, снимок ждёт дальше.
    pub(super) fn record_end_of_frame(&mut self, frame: &DisplayFrame) {
        let plan = *self.resources.plan();
        if let Err(error) =
            self.screen_capture
                .record_end_of_frame(&self.context, frame.command_buffer, frame.image, &plan, frame.slot)
        {
            tracing::warn!(target: "fasticamera::gpu::swapchain", %error, "копия кадра для снимка экрана не записана");
        }
    }
}
