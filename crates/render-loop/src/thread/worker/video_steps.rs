//! Шаги видео на каждом пробуждении потока рендера (D1 §3).
//!
//! Взведённый видеопуть обрабатывает каждый кадр камеры своим сабмитом. Поток зовёт бэкенд на КАЖДОМ
//! пробуждении (тик vsync или таймаут ожидания) ДО решения тика показа: пропуск тика ради схода на ближнюю
//! линию, пропуск «ничего не изменилось» и таймаут acquire экрана не стоят кодеру ни кадра. Пробуждение от
//! прихода кадра не нужно: поток и так просыпается на каждом vsync (≥ 60 Гц), а очередь `EveryFrame`
//! держит кадры до пробуждения без потерь.

use std::time::Duration;

use super::super::frame_clock::FrameClock;
use super::super::monotonic_clock::{MonotonicTimer, SystemMonotonicTimer};
use super::{LOG_TARGET, RenderWorker};
use crate::backend::DisplayBackend;
use crate::viewfinder::VideoWorkload;

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    /// Прогоняет шаги видео бэкенда (без взвода бэкенд ничего не делает). Нечитаемые часы — шаги этого
    /// пробуждения пропускаются (кадры ждут в очереди следующего), с записью в лог.
    pub(super) fn run_video_steps(&mut self) {
        let now = match SystemMonotonicTimer.now() {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "часы рендера не прочитаны: шаги видео отложены");
                return;
            }
        };
        self.guarded(|backend| backend.run_video_steps(now));
    }
}

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    /// Сколько ждать ящик без показа ради видео: срок конфига, пока видеопуть взведён, иначе без срока (`None`).
    /// Неисправный поток бэкенд не спрашивает: камера для него уже не идёт.
    pub(super) fn video_wait_limit_without_presentation(&mut self) -> Option<Duration> {
        match self.armed_video_workload() {
            VideoWorkload::Armed => Some(self.config.video_steps.step_interval_without_display()),
            VideoWorkload::Idle => None,
        }
    }

    /// Шаги видео на итерации без показа (пауза Activity при живой surface): кадры камеры взведённого пути
    /// обрабатываются и пишутся в файл, как с показом. Без взвода — ничего.
    pub(super) fn run_video_steps_without_presentation(&mut self) {
        if self.armed_video_workload() == VideoWorkload::Armed {
            self.run_video_steps();
        }
    }

    /// Ответ бэкенда о взведённом видеопути; неисправный поток — `Idle`.
    fn armed_video_workload(&mut self) -> VideoWorkload {
        self.guarded(|backend| backend.video_workload())
            .unwrap_or(VideoWorkload::Idle)
    }
}
