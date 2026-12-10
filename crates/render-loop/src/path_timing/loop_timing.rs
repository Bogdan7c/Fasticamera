//! Замеры круга потока рендера (CPU) и команда начала окна замера.
//!
//! Владелец — `RenderWorker`: он единственный пишет сюда (`&self`-методы гистограмм нужны лишь затем, чтобы не
//! тащить `&mut` через тело итерации). Сводка считается на опросе диагностики, номер окна и число итераций
//! видны в статусе сразу после команды.

use std::cell::Cell;
use std::time::{Duration, Instant};

use super::histogram::DurationHistogram;
use super::status::{LongestIterationTiming, LoopCpuTiming, MeasurementWindowStatus, WakeReasonCounts};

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
    /// Сон на часах кадров (ожидание тика экрана или пробуждения).
    VsyncWait,
    /// Шаги видео, запущенные пробуждением потока (до и между кадрами экрана).
    VideoSteps,
    RenderFrame,
    AdvanceStills,
    Publish,
    IdleWaitWithoutDisplay,
    VideoStepsWithoutDisplay,
    /// Забор ящика и обработка событий.
    EventHandling,
}

/// Стадии, из которых складывается самый длинный круг окна: накопители текущего круга.
#[derive(Debug, Default, Clone, Copy)]
struct IterationStageSums {
    event_handling: Duration,
    video_steps: Duration,
    sleep: Duration,
    render_frame: Duration,
    advance_stills: Duration,
    publish: Duration,
}

/// Замеры круга потока и счётчики окна.
#[derive(Debug, Default)]
pub(crate) struct LoopTiming {
    window_number: u64,
    iterations: u64,
    /// Когда сводку круга потока пора пересчитать в статусе (пересчёт сканирует корзины, поэтому не на каждой итерации).
    next_refresh_at: Option<Instant>,
    vsync_wait_timeouts: u64,
    /// Почему поток просыпался на часах кадров (окно).
    wake_reasons: WakeReasonCounts,
    /// Стадии текущего круга (обнуляются в конце круга); `Cell`, потому что `record` берёт `&self`.
    current_stages: Cell<IterationStageSums>,
    /// Самый длинный круг окна: одна запись, без истории.
    longest_iteration: LongestIterationTiming,
    iteration: DurationHistogram,
    vsync_wait: DurationHistogram,
    video_steps: DurationHistogram,
    render_frame: DurationHistogram,
    advance_stills: DurationHistogram,
    publish: DurationHistogram,
    idle_wait_without_display: DurationHistogram,
    video_steps_without_display: DurationHistogram,
}

impl LoopTiming {
    /// Записывает длительность стадии.
    pub(crate) fn record(&self, stage: LoopStage, duration: Duration) {
        let mut sums = self.current_stages.get();
        let histogram = match stage {
            LoopStage::Iteration => Some(&self.iteration),
            LoopStage::VsyncWait => {
                sums.sleep += duration;
                Some(&self.vsync_wait)
            }
            LoopStage::VideoSteps => {
                sums.video_steps += duration;
                Some(&self.video_steps)
            }
            LoopStage::RenderFrame => {
                sums.render_frame += duration;
                Some(&self.render_frame)
            }
            LoopStage::AdvanceStills => {
                sums.advance_stills += duration;
                Some(&self.advance_stills)
            }
            LoopStage::Publish => {
                sums.publish += duration;
                Some(&self.publish)
            }
            LoopStage::IdleWaitWithoutDisplay => Some(&self.idle_wait_without_display),
            LoopStage::VideoStepsWithoutDisplay => {
                sums.video_steps += duration;
                Some(&self.video_steps_without_display)
            }
            // Событийная стадия отдельной гистограммы не имеет: она нужна только разбору самого длинного круга.
            LoopStage::EventHandling => {
                sums.event_handling += duration;
                None
            }
        };
        self.current_stages.set(sums);
        if let Some(histogram) = histogram {
            histogram.record(duration);
        }
    }

    /// Записывает время от `started` до сейчас и возвращает «сейчас» (следующая стадия начинается с него).
    pub(crate) fn record_since(&self, stage: LoopStage, started: Instant) -> Instant {
        let now = Instant::now();
        self.record(stage, now.saturating_duration_since(started));
        now
    }

    /// Итерация закончена; `total` — её длительность без сна на ящике. Самая длинная итерация окна запоминается
    /// со своими стадиями (причину долгого круга показывает следующий замер, а не догадка).
    pub(crate) fn note_iteration(&mut self, total: Duration) {
        self.iterations += 1;
        let sums = self.current_stages.replace(IterationStageSums::default());
        if total > self.longest_iteration.total {
            self.longest_iteration = LongestIterationTiming {
                total,
                event_handling: sums.event_handling,
                video_steps: sums.video_steps,
                vsync_wait: sums.sleep,
                render_frame: sums.render_frame,
                advance_stills: sums.advance_stills,
                publish: sums.publish,
                iteration_number: self.iterations,
            };
        }
    }

    /// Пробуждение потока на часах кадров по причине `reason`.
    pub(crate) fn note_wake(&mut self, reason: crate::path_timing::WakeReason) {
        self.wake_reasons.note(reason);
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
            &self.video_steps,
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
        self.wake_reasons = WakeReasonCounts::default();
        self.current_stages.set(IterationStageSums::default());
        self.longest_iteration = LongestIterationTiming::default();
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
            video_steps: self.video_steps.summary(),
            render_frame: self.render_frame.summary(),
            advance_stills: self.advance_stills.summary(),
            publish: self.publish.summary(),
            idle_wait_without_display: self.idle_wait_without_display.summary(),
            video_steps_without_display: self.video_steps_without_display.summary(),
            vsync_wait_timeouts: self.vsync_wait_timeouts,
            wake_reasons: self.wake_reasons,
            longest_iteration: self.longest_iteration,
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
        timing.note_iteration(Duration::from_millis(80));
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

    #[test]
    fn the_longest_iteration_keeps_its_own_stages_and_only_the_longest() {
        let mut timing = LoopTiming::default();
        // Короткий круг: 5 мс кадра.
        timing.record(LoopStage::RenderFrame, Duration::from_millis(5));
        timing.note_iteration(Duration::from_millis(6));
        // Длинный круг: 70 мс кадра, 4 мс шагов видео, 2 мс событий.
        timing.record(LoopStage::EventHandling, Duration::from_millis(2));
        timing.record(LoopStage::VideoSteps, Duration::from_millis(4));
        timing.record(LoopStage::RenderFrame, Duration::from_millis(70));
        timing.note_iteration(Duration::from_millis(80));
        // Следующий короткий круг не затирает запись и не наследует стадии прошлого.
        timing.record(LoopStage::Publish, Duration::from_millis(1));
        timing.note_iteration(Duration::from_millis(3));
        let longest = timing.snapshot().longest_iteration;
        assert_eq!(longest.total, Duration::from_millis(80));
        assert_eq!(longest.render_frame, Duration::from_millis(70));
        assert_eq!(longest.video_steps, Duration::from_millis(4));
        assert_eq!(longest.event_handling, Duration::from_millis(2));
        assert_eq!(
            longest.publish,
            Duration::ZERO,
            "стадии круга не перетекают из соседних"
        );
        assert_eq!(longest.iteration_number, 2);
        timing.start_window();
        assert_eq!(timing.snapshot().longest_iteration, LongestIterationTiming::default());
    }
}
