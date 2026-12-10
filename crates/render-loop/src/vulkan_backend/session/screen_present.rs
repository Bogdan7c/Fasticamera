//! Отдача показа кадра экрана «после готовности GPU» (пакет P3b сессии video 11a).
//!
//! # Зачем
//! Драйвер внутри `vkQueuePresentKHR` ждёт завершения работы GPU над картинкой, если её fence ещё не сигнален. На
//! телефоне `queue_present` экрана стоил p95 3–4 мс при свободной GPU и 13–18 мс (максимум 55–75 мс) при забитой:
//! поток рендера стоял в показе и не обрабатывал кадры камеры. При взведённом видеопути показ экрана поэтому откладывается
//! до сигнала fence кадра: `DisplayTarget` запоминает показ (`PresentTiming::AfterGpuDone`), а владелец кадра экрана
//! (`AttachedDisplay`) отдаёт его здесь, когда GPU закончил: на тике экрана, на пробуждении по событию «GPU закончил»
//! или на приходе кадра камеры.
//!
//! # Правила
//! * Отдача откладывается только при взведённом видеопути и значении `display_present = after_gpu_done`. В фото-режиме
//!   показ идёт сразу: поздний захват фото-видоискателя рассчитан на момент отдачи, лишнее пробуждение сдвинуло бы
//!   задержку видоискателя.
//! * Пока предыдущий кадр экрана не отдан, новый не начинается: тик ждёт отдачи короткий бюджет
//!   (`video_steps.display_acquire_budget_ms`, как раньше ждал слот в acquire), потом пропускается и считается
//!   отдельной причиной (`ticks_skipped_previous_present_pending`), файл от этого не страдает.
//! * Отдача не ждёт GPU: только опрос fence (`PresentRelease::WhenGpuDone`). Снятие взвода не отменяет отдачу: отложенный
//!   показ уходит на следующем пробуждении как обычно.

use std::time::{Duration, Instant};

use gpu_vulkan::swapchain::{
    PendingPresentRelease, PresentOutcome as GpuPresentOutcome, PresentRelease, PresentTiming, SwapchainError,
};

use super::AttachedDisplay;
use crate::config::DisplayPresentTiming;
use crate::path_timing::DisplayFrameStage;
use crate::viewfinder::VideoWorkload;

/// Как часто тик опрашивает fence кадра экрана, пока ждёт его в пределах бюджета.
const SETTLE_POLL_INTERVAL: Duration = Duration::from_micros(100);

/// Есть ли у экрана показ, ждущий готовности GPU, после попытки его отдать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScreenPresentState {
    /// Отдавать нечего (или показ только что ушёл): новый кадр экрана можно начинать.
    Clear,
    /// Предыдущий кадр экрана сабмичен, GPU ещё не закончил: новый кадр не начинается.
    StillWaiting,
}

impl AttachedDisplay {
    /// Когда отдавать в показ кадр экрана, который сейчас рисуется (правило владельца кадра экрана).
    pub(super) fn screen_present_timing(&self) -> PresentTiming {
        let armed = self.video_workload() == VideoWorkload::Armed;
        match (self.display_present, armed) {
            (DisplayPresentTiming::AfterGpuDone, true) => PresentTiming::AfterGpuDone,
            (DisplayPresentTiming::AfterGpuDone, false) | (DisplayPresentTiming::ImmediatelyAfterSubmit, _) => {
                PresentTiming::Immediate
            }
        }
    }

    /// Отдаёт отложенный показ экрана, если GPU закончил кадр; пишет в измеритель время от сабмита до отдачи.
    /// Исход `SUBOPTIMAL`/`OUT_OF_DATE` помечает цепочку устаревшей (пересоздание сделает поток). Ошибку вызова показа
    /// возвращает вызывающему: на тике она становится исходом кадра, между тиками её достаточно записать в журнал.
    pub(super) fn settle_screen_present(&mut self) -> Result<ScreenPresentState, SwapchainError> {
        let Some(chain) = self.chain.as_mut() else {
            return Ok(ScreenPresentState::Clear);
        };
        match chain.target.release_pending_present(PresentRelease::WhenGpuDone)? {
            PendingPresentRelease::NothingPending => Ok(ScreenPresentState::Clear),
            PendingPresentRelease::StillRunning => Ok(ScreenPresentState::StillWaiting),
            PendingPresentRelease::Released {
                outcome,
                since_submit,
                queue_present,
            } => {
                self.path_timing
                    .record_display_stage(DisplayFrameStage::SubmitToPresent, since_submit);
                self.path_timing
                    .record_display_stage(DisplayFrameStage::QueuePresent, queue_present);
                if matches!(
                    outcome,
                    GpuPresentOutcome::Suboptimal { .. } | GpuPresentOutcome::NeedsRecreate
                ) {
                    // Кадр показан (или нет), цепочку пересоздадим на следующем тике.
                    self.recreate_pending = true;
                }
                Ok(ScreenPresentState::Clear)
            }
        }
    }

    /// То же на тике экрана: GPU даётся короткий бюджет (`video_steps.display_acquire_budget_ms`, как и прежнему
    /// ожиданию слота в acquire), потом тик пропускается. Дольше ждать нельзя: кадры камеры ждут обработки.
    pub(super) fn settle_screen_present_within(
        &mut self,
        budget: Duration,
    ) -> Result<ScreenPresentState, SwapchainError> {
        let started = Instant::now();
        loop {
            match self.settle_screen_present()? {
                ScreenPresentState::Clear => return Ok(ScreenPresentState::Clear),
                ScreenPresentState::StillWaiting if started.elapsed() >= budget => {
                    return Ok(ScreenPresentState::StillWaiting);
                }
                ScreenPresentState::StillWaiting => std::thread::sleep(SETTLE_POLL_INTERVAL),
            }
        }
    }

    /// Между кадрами (пробуждение без тика): отдаёт показ, если GPU закончил. Ошибка — только в журнал: следующий
    /// `acquire` сообщит о потерянной поверхности или устройстве настоящим исходом.
    pub(super) fn release_screen_present_between_frames(&mut self) {
        if let Err(error) = self.settle_screen_present() {
            tracing::warn!(
                target: super::LOG_TARGET,
                %error,
                "отложенный показ экрана не ушёл между кадрами"
            );
        }
    }
}
