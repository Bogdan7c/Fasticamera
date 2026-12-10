//! Показ кадра, отложенный до готовности GPU ([`PresentTiming::AfterGpuDone`]).
//!
//! # Зачем
//! Драйвер Vulkan внутри `vkQueuePresentKHR` ждёт завершения работы GPU над картинкой, если её fence ещё не сигнален:
//! поток рендера стоит в показе (на телефоне p95 3-4 мс при свободной GPU, до 13-18 мс и максимум 55-75 мс при
//! забитой) и не обрабатывает кадры камеры. Здесь `vkQueuePresentKHR` откладывается до момента, когда fence слота
//! кадра сигнален: тогда драйверу ждать нечего.
//!
//! # Инварианты
//! * Отложенный показ не больше одного: пока он не ушёл, `acquire` отказывает ошибкой состояния (картинка и слот
//!   кольца заняты, новый кадр начинать нельзя). Вызывающий проверяет `has_pending_present` и пропускает такт.
//! * Показ уходит строго по fence СВОЕГО слота: `Released` без готовности GPU возможен только в режиме
//!   [`PresentRelease::Immediately`] (переходы, где ждать всё равно).
//! * Пересоздание и отсоединение цели сначала отдают отложенный показ (семафор «рендер готов» уже просигналит
//!   сабмит), иначе картинка осталась бы выданной и не показанной.
//! * Метка времени кадра (`desired_present_time`) запоминается при сабмите и применяется при отдаче.

use std::time::Instant;

use super::TargetState;
use crate::error::GpuError;
use crate::frame_ring::SlotIndex;
use crate::swapchain::SwapchainError;
use crate::swapchain::frame::{DisplayFrame, PendingPresentRelease, PresentOutcome, PresentRelease, PresentRequest};

/// Картинка, которую ставят в очередь показа: то, что нужно `vkQueuePresentKHR` от кадра.
#[derive(Debug, Clone, Copy)]
pub(super) struct PresentedImage {
    pub(super) frame_index: u32,
    pub(super) image_index: u32,
}

impl PresentedImage {
    pub(super) fn of_frame(frame: &DisplayFrame) -> Self {
        Self {
            frame_index: frame.frame_index,
            image_index: frame.image_index,
        }
    }
}

/// Показ, ждущий готовности GPU.
#[derive(Debug, Clone, Copy)]
pub(super) struct PendingPresent {
    image: PresentedImage,
    slot: SlotIndex,
    /// Acquire сообщил `SUBOPTIMAL`: после показа swapchain надо пересоздать.
    acquired_suboptimal: bool,
    request: PresentRequest,
    /// Когда принят сабмит кадра (начало ожидания показа).
    submitted_at: Instant,
}

impl PendingPresent {
    pub(super) fn of_frame(frame: &DisplayFrame, request: PresentRequest, submitted_at: Instant) -> Self {
        Self {
            image: PresentedImage::of_frame(frame),
            slot: frame.slot,
            acquired_suboptimal: frame.acquired_suboptimal,
            request,
            submitted_at,
        }
    }
}

impl TargetState {
    /// Запоминает показ до готовности GPU. Второй отложенный показ невозможен: `acquire` не выдаёт кадр, пока
    /// первый не ушёл; нарушение — ошибка состояния, а не молчаливая потеря кадра.
    pub(super) fn defer_present(&mut self, pending: PendingPresent) -> Result<PresentOutcome, SwapchainError> {
        if self.pending_present.is_some() {
            return Err(GpuError::InvalidState {
                what: "второй показ отложен, пока предыдущий не ушёл".to_owned(),
            }
            .into());
        }
        let present_id = pending.image.frame_index;
        self.pending_present = Some(pending);
        Ok(PresentOutcome::Deferred { present_id })
    }

    /// Есть ли показ, ждущий готовности GPU.
    pub(in crate::swapchain) fn has_pending_present(&self) -> bool {
        self.pending_present.is_some()
    }

    /// `acquire` не выдаёт кадр, пока предыдущий показ не ушёл.
    pub(super) fn refuse_acquire_while_present_is_pending(&self) -> Result<(), SwapchainError> {
        match &self.pending_present {
            Some(pending) => Err(GpuError::InvalidState {
                what: format!(
                    "кадр {} сабмичен, но его показ ждёт готовности GPU (release_pending_present)",
                    pending.image.frame_index
                ),
            }
            .into()),
            None => Ok(()),
        }
    }

    /// Отдаёт отложенный показ: по готовности GPU (опрос без ожидания) или безусловно.
    pub(in crate::swapchain) fn release_pending_present(
        &mut self,
        release: PresentRelease,
    ) -> Result<PendingPresentRelease, SwapchainError> {
        let Some(pending) = self.pending_present else {
            return Ok(PendingPresentRelease::NothingPending);
        };
        if release == PresentRelease::WhenGpuDone && !self.ring.is_slot_finished(pending.slot)? {
            return Ok(PendingPresentRelease::StillRunning);
        }
        self.pending_present = None;
        let queue_present_started = Instant::now();
        let queued = self.queue_present(pending.image, pending.request)?;
        let queue_present = queue_present_started.elapsed();
        let outcome = self.settle_present_outcome(queued, pending.acquired_suboptimal);
        Ok(PendingPresentRelease::Released {
            outcome,
            since_submit: pending.submitted_at.elapsed(),
            queue_present,
        })
    }

    /// Перед ожиданием GPU (пересоздание, отсоединение): отложенный показ уходит безусловно. Ошибка показа здесь
    /// не фатальна (swapchain всё равно пересоздаётся или уничтожается), её достаточно записать в журнал.
    pub(super) fn flush_pending_present_before_teardown(&mut self) {
        if let Err(error) = self.release_pending_present(PresentRelease::Immediately) {
            tracing::warn!(
                target: "fasticamera::gpu::swapchain",
                %error,
                "отложенный показ не ушёл перед пересозданием/отсоединением цели"
            );
        }
    }
}
