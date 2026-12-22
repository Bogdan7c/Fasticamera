//! Снятие взвода видеопути по частям (FixB2 #14): команда `Disarm` принимается сразу, а разбор идёт на пробуждениях
//! потока рендера и ни на чём не блокируется.
//!
//! Порядок: (1) если стоп ещё дописывает хвост, кадры идут обычными шагами и хвост закрывает
//! `finish_encoder_after_stop`; (2) хвоста нет — новые шаги не отправляются и кольцо шагов опрашивается на простой;
//! (3) простой подтверждён (шаги и сабмиты показа) — `finish_take_down` возвращает лизинги и уничтожает цепочку.
//! Срок ожидания простоя — `STEP_DRAIN_TIMEOUT`: GPU не освободился — учтённая утечка, как раньше, но поток не стоит.
//! Блокирующее снятие остаётся только там, где результат нужен немедленно (перевзвод, закрытие сессии).

use gpu_vulkan::swapchain::DisplayTarget;

use super::super::pipelines::CameraPipelines;
use super::super::video_path::step_ring::STEP_DRAIN_TIMEOUT;
use super::super::video_path::teardown::{TeardownAction, TeardownStage};
use super::{CameraSession, LOG_TARGET};
use crate::step_mode::decision_instant;

impl CameraSession {
    /// Начинает снятие взвода: этап хвоста или сразу ожидание простоя шагов. Повторный вызов ничего не меняет.
    pub(super) fn begin_video_teardown(&mut self) {
        let tail_pending = self.stop_tail_pending();
        let Some(armed) = self.video_path.armed_mut() else {
            return;
        };
        if armed.teardown.is_none() {
            armed.teardown = Some(TeardownStage::begin(tail_pending, decision_instant(&self.time)));
        }
    }

    /// Кодер ещё дописывает хвост стопа (кадр границы не запланирован, срок хвоста не вышел, закрытие не начато).
    fn stop_tail_pending(&mut self) -> bool {
        let closing = self
            .video_path
            .armed()
            .is_some_and(|armed| armed.encoder_close.is_some());
        !closing
            && self
                .video_path
                .encoder_mut()
                .is_some_and(|encoder| encoder.feed().is_stopping() && !encoder.feed().is_finished())
    }

    /// Двигает снятие на один шаг. Вызывается на каждом пробуждении потока; ничего не ждёт: «свободен ли GPU» — опрос.
    pub(in crate::vulkan_backend) fn progress_video_teardown(
        &mut self,
        display: &DisplayTarget,
        pipelines: &mut CameraPipelines,
    ) {
        if !self.video_path.armed().is_some_and(|armed| armed.teardown.is_some()) {
            return;
        }
        // Видеофото в полёте читает выход цепочки: сначала двигаем его, и только завершённое не мешает простою.
        self.poll_video_still_measured(pipelines);
        let still_idle = !self.video_path.still_reads_chain_output();
        let tail_pending = self.stop_tail_pending();
        let Some(armed) = self.video_path.armed_mut() else {
            return;
        };
        let Some(mut stage) = armed.teardown else {
            return;
        };
        // Простой — это И шаги видео, И сабмиты показа, И видеофото: все они читают выход цепочки.
        let gpu_idle = armed.steps.is_idle() && display_submits_idle(display) && still_idle;
        let action = stage.advance(tail_pending, gpu_idle, decision_instant(&self.time), STEP_DRAIN_TIMEOUT);
        armed.teardown = Some(stage);
        match action {
            TeardownAction::WaitForTail | TeardownAction::WaitForSteps => {}
            TeardownAction::TearDown { steps_idle } => self.finish_take_down(display, pipelines, steps_idle),
        }
    }
}

/// Сабмиты показа закончены — опрос без ожидания. Ошибка опроса в лог и «не простаивает»: уничтожать нечего.
fn display_submits_idle(display: &DisplayTarget) -> bool {
    match display.submitted_frames_idle() {
        Ok(idle) => idle,
        Err(error) => {
            tracing::error!(target: LOG_TARGET, %error, "опрос сабмитов показа не удался");
            false
        }
    }
}
