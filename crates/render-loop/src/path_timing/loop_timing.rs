//! Замеры круга потока рендера (CPU) и команда начала окна замера.
//!
//! Владелец — `RenderWorker`: он единственный пишет сюда (`&self`-методы гистограмм нужны лишь затем, чтобы не
//! тащить `&mut` через тело итерации). Сводка считается на опросе диагностики, номер окна и число итераций
//! видны в статусе сразу после команды.

use std::time::{Duration, Instant};

use super::histogram::DurationHistogram;
use super::status::{LoopCpuTiming, MeasurementWindowStatus};

/// Команда измерителю (через почтовый ящик потока рендера, как команды сценариев).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingCommand {
    /// Начать новое окно замера: обнулить все сводки и счётчики измерителя (поток и бэкенд), увеличить номер окна.
    StartWindow,
}

/// Стадия круга потока.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopStage {
    Iteration,
    VsyncWait,
    VideoStepsBeforeVsync,
    RenderFrame,
    AdvanceStills,
    Publish,
    IdleWaitWithoutDisplay,
    VideoStepsWithoutDisplay,
}

/// Замеры круга потока и счётчики окна.
#[derive(Debug, Default)]
pub(crate) struct LoopTiming {
    window_number: u64,
    iterations: u64,
    /// Когда сводку круга потока пора пересчитать в статусе (пересчёт сканирует корзины, поэтому не на каждой итерации).
    next_refresh_at: Option<Instant>,
    vsync_wait_timeouts: u64,
    iteration: DurationHistogram,
    vsync_wait: DurationHistogram,
    video_steps_before_vsync: DurationHistogram,
    render_frame: DurationHistogram,
    advance_stills: DurationHistogram,
    publish: DurationHistogram,
    idle_wait_without_display: DurationHistogram,
    video_steps_without_display: DurationHistogram,
}

impl LoopTiming {
    /// Записывает длительность стадии.
    pub(crate) fn record(&self, stage: LoopStage, duration: Duration) {
        let histogram = match stage {
            LoopStage::Iteration => &self.iteration,
            LoopStage::VsyncWait => &self.vsync_wait,
            LoopStage::VideoStepsBeforeVsync => &self.video_steps_before_vsync,
            LoopStage::RenderFrame => &self.render_frame,
            LoopStage::AdvanceStills => &self.advance_stills,
            LoopStage::Publish => &self.publish,
            LoopStage::IdleWaitWithoutDisplay => &self.idle_wait_without_display,
            LoopStage::VideoStepsWithoutDisplay => &self.video_steps_without_display,
        };
        histogram.record(duration);
    }

    /// Записывает время от `started` до сейчас и возвращает «сейчас» (следующая стадия начинается с него).
    pub(crate) fn record_since(&self, stage: LoopStage, started: Instant) -> Instant {
        let now = Instant::now();
        self.record(stage, now.saturating_duration_since(started));
        now
    }

    /// Итерация закончена.
    pub(crate) fn note_iteration(&mut self) {
        self.iterations += 1;
    }

    /// Ожидание vsync кончилось таймаутом.
    pub(crate) fn note_vsync_wait_timeout(&mut self) {
        self.vsync_wait_timeouts += 1;
    }

    /// Начало нового окна: сводки и счётчики сброшены, номер окна вырос.
    pub(crate) fn start_window(&mut self) {
        for histogram in [
            &self.iteration,
            &self.vsync_wait,
            &self.video_steps_before_vsync,
            &self.render_frame,
            &self.advance_stills,
            &self.publish,
            &self.idle_wait_without_display,
            &self.video_steps_without_display,
        ] {
            histogram.clear();
        }
        self.iterations = 0;
        self.vsync_wait_timeouts = 0;
        self.window_number += 1;
        self.next_refresh_at = None;
    }

    /// Пора ли пересчитать сводку круга потока в статусе: не чаще раза в `interval`. Нужно потому, что без показа
    /// (пауза Activity при записи) опрос диагностики бэкенда не идёт, а сводка потока всё равно должна обновляться.
    pub(crate) fn take_refresh_due(&mut self, interval: Duration) -> bool {
        let now = Instant::now();
        if self.next_refresh_at.is_some_and(|due| now < due) {
            return false;
        }
        self.next_refresh_at = Some(now + interval);
        true
    }

    /// Номер окна и число итераций.
    pub(crate) fn window(&self) -> MeasurementWindowStatus {
        MeasurementWindowStatus {
            number: self.window_number,
            iterations: self.iterations,
        }
    }

    /// Сводка круга потока (сканирует корзины).
    pub(crate) fn snapshot(&self) -> LoopCpuTiming {
        LoopCpuTiming {
            iteration: self.iteration.summary(),
            vsync_wait: self.vsync_wait.summary(),
            video_steps_before_vsync: self.video_steps_before_vsync.summary(),
            render_frame: self.render_frame.summary(),
            advance_stills: self.advance_stills.summary(),
            publish: self.publish.summary(),
            idle_wait_without_display: self.idle_wait_without_display.summary(),
            video_steps_without_display: self.video_steps_without_display.summary(),
            vsync_wait_timeouts: self.vsync_wait_timeouts,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_window_resets_samples_and_counters_and_bumps_the_number() {
        let mut timing = LoopTiming::default();
        timing.record(LoopStage::RenderFrame, Duration::from_millis(80));
        timing.note_iteration();
        timing.note_vsync_wait_timeout();
        assert_eq!(
            timing.window(),
            MeasurementWindowStatus {
                number: 0,
                iterations: 1
            }
        );
        timing.start_window();
        assert_eq!(
            timing.window(),
            MeasurementWindowStatus {
                number: 1,
                iterations: 0
            }
        );
        assert_eq!(
            timing.snapshot(),
            LoopCpuTiming::default(),
            "данные после сброса не содержат старых выборок"
        );
        timing.record(LoopStage::RenderFrame, Duration::from_millis(3));
        assert_eq!(timing.snapshot().render_frame.max, Duration::from_millis(3));
        timing.start_window();
        assert_eq!(timing.window().number, 2);
    }
}
