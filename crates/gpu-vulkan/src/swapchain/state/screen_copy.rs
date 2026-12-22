//! Копии картинки показа в состоянии цели (только ПК): снимок по запросу (`sim-07`, E154) и копии каждого кадра
//! (`sim-10`) — взвод, запись в кадр, выдача.
//!
//! Логика копии и перевода пикселей — в [`super::super::screen_capture`]; здесь только то, что требует полей
//! состояния цели: план swapchain, контекст и кольцо кадров (fence слота).

use super::TargetState;
use crate::error::GpuError;
use crate::image_readback::ImageBeforeCopy;
use crate::swapchain::frame::DisplayFrame;
use crate::swapchain::frame_readbacks::{FrameReadback, FrameReadbacks, ReadbackImage};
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

    /// Включает копии каждого показанного кадра (см. [`crate::swapchain::DisplayTarget::request_frame_readbacks`]).
    pub(in crate::swapchain) fn enable_frame_readbacks(&mut self) -> Result<(), ScreenCaptureError> {
        if !self
            .resources
            .plan()
            .usage
            .contains(ash::vk::ImageUsageFlags::TRANSFER_SRC)
        {
            return Err(ScreenCaptureError::NotSupported {
                reason: "картинки swapchain созданы без TRANSFER_SRC (поверхность не позволяет копию)".to_owned(),
            });
        }
        self.frame_readbacks.get_or_insert_with(FrameReadbacks::default);
        Ok(())
    }

    /// Готовые копии кадров по порядку; без ожидания. Копии не включены — пусто.
    pub(in crate::swapchain) fn take_frame_readbacks(&mut self) -> Vec<FrameReadback> {
        let ring = &self.ring;
        self.frame_readbacks.as_mut().map_or_else(Vec::new, |readbacks| {
            readbacks.take_finished(|slot| ring.is_slot_finished(slot))
        })
    }

    /// Завершает запись кадра переходом в показ; если снимок взведён или включены копии кадров — с копией картинки.
    /// Отказ подготовить копию не роняет кадр: кадр уходит как обычно, причина — в журнал, снимок ждёт дальше.
    pub(super) fn record_end_of_frame(&mut self, frame: &DisplayFrame) {
        // Копия кадра встаёт за снимком (картинка уже в показе) или сама заменяет обычный переход.
        let before_readback = if self.frame_readbacks.is_none() || self.screen_capture.wants_copy() {
            self.record_screen_capture_or_present_transition(frame);
            ImageBeforeCopy::PresentReady
        } else {
            ImageBeforeCopy::ColorAttachment
        };
        if let Err(error) = self.record_frame_readback(frame, before_readback) {
            tracing::error!(target: "fasticamera::gpu::swapchain", %error, "копия кадра показа не записана");
            if before_readback == ImageBeforeCopy::ColorAttachment {
                self.record_screen_capture_or_present_transition(frame);
            }
        }
    }

    /// Прежний конец кадра: копия снимка, если он взведён, иначе обычный переход в показ.
    fn record_screen_capture_or_present_transition(&mut self, frame: &DisplayFrame) {
        let plan = *self.resources.plan();
        if let Err(error) =
            self.screen_capture
                .record_end_of_frame(&self.context, frame.command_buffer, frame.image, &plan, frame.slot)
        {
            tracing::warn!(target: "fasticamera::gpu::swapchain", %error, "копия кадра для снимка экрана не записана");
        }
    }

    fn record_frame_readback(&mut self, frame: &DisplayFrame, before: ImageBeforeCopy) -> Result<(), GpuError> {
        let plan = *self.resources.plan();
        let Some(readbacks) = self.frame_readbacks.as_mut() else {
            return Ok(());
        };
        let image = ReadbackImage {
            slot: frame.slot,
            frame_index: frame.frame_index,
            image: frame.image,
            extent: plan.extent,
            format: plan.surface_format.format,
        };
        readbacks.record(&self.context, frame.command_buffer, image, before)
    }
}
