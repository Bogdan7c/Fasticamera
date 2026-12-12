//! Измеритель видеопути на уровне кадра экрана (`AttachedDisplay`): обёртка с общим временем кадра, разбивка
//! ожиданий acquire и сабмита, подавление показа экрана замером A/B.
//!
//! Вынесено из `session.rs` (предел размера модуля). Здесь нет ожиданий и выделений: только чтение монотонных
//! часов и запись в `PathTimingRecorder`. Стадии «план UI» и «запись команд» замеряет сама сессия камеры
//! (`camera/session.rs`): они внутри её `draw_and_present`.

use std::time::Instant;

use gpu_vulkan::swapchain::DisplayTarget;

use super::{AttachedDisplay, Painter};
use crate::backend::{FrameTiming, LatchWaitResult, PresentOutcome};
use crate::path_timing::{DisplayFrameStage, PathTimingRecorder};

use super::super::camera::UiOverlayState;

impl AttachedDisplay {
    /// Один кадр экрана с измерением: общее время `render_and_present` целиком пишется в сводку кадра.
    pub(in crate::vulkan_backend) fn render_and_present(
        &mut self,
        timing: FrameTiming,
        ui: &mut UiOverlayState,
    ) -> PresentOutcome {
        let started = Instant::now();
        self.path_timing.note_display_frame_started();
        let outcome = self.render_and_present_stages(timing, ui);
        self.path_timing
            .record_display_stage_since(DisplayFrameStage::FrameTotal, started);
        // Журнал: запись `screen_tick` на каждый тик, дошедший до бэкенда (факты собрали места их рождения).
        self.journal_screen_tick(timing.frame_index, &outcome);
        outcome
    }

    /// Подавлен ли показ экрана замером A/B (`SuppressibleGpuWork::ScreenPresentation`). Тестовый паттерн не
    /// подавляется: команда подавления существует только у камеры.
    pub(super) fn screen_presentation_suppressed(&self) -> bool {
        match self.chain.as_ref().map(|chain| &chain.painter) {
            Some(Painter::Camera { session, .. }) => session.screen_presentation_suppressed(),
            _ => false,
        }
    }

    /// Стадии кадра после сабмита: ожидание позднего захвата, сабмит команд и `vkQueuePresentKHR`. Тик, пропущенный
    /// как «ничего не изменилось», сабмита не делал — его стадии в сводки не идут.
    pub(super) fn note_frame_submit_stages(&self, latch_result: LatchWaitResult, outcome: &PresentOutcome) {
        if let Some(cpu_timing) = self.last_frame_cpu_timing.as_ref()
            && latch_result != LatchWaitResult::NotRequested
        {
            self.path_timing
                .record_display_stage(DisplayFrameStage::LatchWait, cpu_timing.latch_wait);
        }
        if *outcome == PresentOutcome::SkippedUnchanged {
            return;
        }
        let Some(chain) = self.chain.as_ref() else {
            return;
        };
        if let Some(split) = chain.target.last_present_cpu() {
            self.path_timing
                .record_display_stage(DisplayFrameStage::Submit, split.submit);
            // Отложенный показ вызова не делал: его время (и время от сабмита до отдачи) пишется при отдаче.
            if !chain.target.has_pending_present() {
                self.path_timing
                    .record_display_stage(DisplayFrameStage::QueuePresent, split.queue_present);
            }
        }
    }
}

/// Разбивка ожидания последнего настоящего `acquire_frame`: fence слота и `vkAcquireNextImageKHR` отдельно.
pub(super) fn note_acquire_wait(path_timing: &PathTimingRecorder, target: &DisplayTarget) {
    let split = target.last_acquire_wait();
    path_timing.record_display_stage(DisplayFrameStage::SlotFenceWait, split.slot_fence_wait);
    path_timing.record_display_stage(DisplayFrameStage::AcquireImage, split.image_acquire);
}
