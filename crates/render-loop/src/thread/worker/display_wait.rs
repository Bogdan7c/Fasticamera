//! Ожидание тика экрана с пробуждениями видеопути (сессия video 11a).
//!
//! Поток спит на часах кадров, но не только до тика: приход кадра камеры будит его сразу (шаг видео стартует без
//! ожидания следующего такта), а пока GPU работает над шагом или отложенным показом, он просыпается коротким
//! опросом, чтобы отдать кадр кодеру сразу после готовности GPU. Экран идёт своим тактом: тик запускает кадр экрана,
//! но видео его не ждёт и не опаздывает из-за него дольше длины самого кадра экрана.
//!
//! Предел всего ожидания — [`Wait`]: в пошаговом режиме он идёт по часам водителя. Перед каждым сном поток ведомого
//! водителем прогона отдаёт все ответы видеокарты (`step_answers.rs`).

use std::time::Instant;

use shell_contract::turns::Wait;

use super::super::frame_clock::{FrameClock, FrameWait};
use super::super::status::FaultKind;
use super::RenderWorker;
use crate::backend::DisplayBackend;
use crate::path_timing::{LoopStage, WakeReason};
use crate::viewfinder::VideoWorkload;

/// Чем кончилось ожидание тика.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DisplayWait {
    /// Тик пришёл, кадр экрана выполнен.
    FrameRendered,
    /// Кадра экрана нет: таймаут, остановка часов или в ящике появилось дело — цикл вернётся к ящику.
    NoFrame,
}

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    /// Считает причины пробуждения `Woken` по пульту: «пришёл кадр» и «GPU закончил» отдельно. Пробуждение без причин
    /// пульта (другое событие часов) идёт в «пришёл кадр»: оно будит тем же путём и означает «посмотри очередь».
    fn note_wake_causes(&mut self) {
        let causes = self.render_wake.take_causes();
        if causes.gpu_done {
            self.loop_timing.note_wake(WakeReason::GpuDone);
        }
        if causes.frame_arrival || causes.is_empty() {
            self.loop_timing.note_wake(WakeReason::FrameArrival);
        }
    }

    /// Ждёт тик не дольше `vsync_wait_timeout`, обрабатывая видео на каждом пробуждении, и рисует кадр экрана.
    pub(super) fn present_next_frame(&mut self, workload: VideoWorkload) -> DisplayWait {
        let full_wait = Wait::begin_limited(self.config.vsync_wait_timeout());
        loop {
            // Видео — до сна и после каждого пробуждения: приход кадра или готовность GPU обрабатываются сразу.
            self.drive_video_steps(workload, LoopStage::VideoSteps);
            self.settle_answers_before_sleep();
            let remaining = full_wait.remaining().unwrap_or_default();
            if remaining.is_zero() {
                self.loop_timing.note_vsync_wait_timeout();
                return DisplayWait::NoFrame;
            }
            let slice = self
                .video_wake_interval(workload)
                .map_or(remaining, |interval| interval.min(remaining));
            let sleep_started = Instant::now();
            let wait = self.clock.wait_next_frame_or_wake(slice);
            self.loop_timing.record_since(LoopStage::VsyncWait, sleep_started);
            match wait {
                FrameWait::Tick(tick) => {
                    self.loop_timing.note_wake(WakeReason::DisplayTick);
                    // Кадр камеры мог прийти, пока часы отдавали тик: он обрабатывается раньше кадра экрана.
                    self.drive_video_steps(workload, LoopStage::VideoSteps);
                    let frame_started = Instant::now();
                    self.render_frame(tick);
                    self.loop_timing.record_since(LoopStage::RenderFrame, frame_started);
                    return DisplayWait::FrameRendered;
                }
                FrameWait::Woken => self.note_wake_causes(),
                FrameWait::TimedOut => {
                    self.loop_timing.note_wake(WakeReason::Timer);
                    // Срок всего ожидания вышел (а не короткий срок видеопути): тика нет, как раньше.
                    if slice >= remaining {
                        self.loop_timing.note_vsync_wait_timeout();
                        return DisplayWait::NoFrame;
                    }
                }
                FrameWait::Stopped => {
                    self.enter_fault(FaultKind::ClockStopped, "источник vsync остановлен".to_owned());
                    // Неисправность видна в статусе сразу, а не по сроку редкой публикации.
                    self.publish_now();
                    return DisplayWait::NoFrame;
                }
            }
            // Команды и остановка не ждут конца тика: дело в ящике возвращает цикл к нему.
            if self.receiver.has_pending() {
                return DisplayWait::NoFrame;
            }
        }
    }
}
