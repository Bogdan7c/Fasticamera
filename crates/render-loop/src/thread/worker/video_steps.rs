//! Шаги видео на пробуждениях потока рендера (D1 §3, сессия video 11a).
//!
//! Взведённый видеопуть обрабатывает каждый кадр камеры своим сабмитом. Поток зовёт бэкенд на КАЖДОМ пробуждении:
//! от прихода кадра камеры ([`crate::thread::RenderWake`]), от срока опроса GPU, от тика экрана. Привязки к такту
//! экрана нет: пропуск тика ради схода на ближнюю линию, пропуск «ничего не изменилось», таймаут acquire и даже
//! молчащий vsync не стоят кодеру ни кадра, а кадр камеры не ждёт начала обработки следующего такта.
//!
//! Здесь только вызов бэкенда и расчёт срока следующего пробуждения; что делать на шаге, решает бэкенд.

use std::time::{Duration, Instant};

use super::super::frame_clock::FrameClock;
use super::{LOG_TARGET, RenderWorker};
use crate::backend::{DisplayBackend, VideoStepHintReporting};
use crate::path_timing::LoopStage;
use crate::viewfinder::{VideoGpuWatch, VideoWorkload};

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    /// Прогоняет шаги видео бэкенда, если путь взведён (`workload`); время идёт в стадию `stage` измерителя.
    /// Нечитаемые часы — шаги этого пробуждения пропускаются (кадры ждут в очереди следующего), с записью в лог.
    pub(super) fn drive_video_steps(&mut self, workload: VideoWorkload, stage: LoopStage) {
        if workload != VideoWorkload::Armed {
            return;
        }
        let started = Instant::now();
        // Шаги решают по времени (метки файла, сроки хвоста и заполнителя): часы порта.
        let now = match self.time.monotonic() {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "часы рендера не прочитаны: шаги видео отложены");
                self.guarded(|backend| backend.note_video_clock_failure());
                return;
            }
        };
        self.guarded(|backend| backend.run_video_steps(now));
        self.loop_timing.record_since(stage, started);
        self.report_finished_video_steps();
        // Шаги на пробуждении установили готовый приёмник кодера (или отказ его построения): итог в журнал.
        self.collect_finished_video_probe_commands();
    }

    /// Отдаёт модулю ADPF работы шагов, чьи метки GPU собраны на этом пробуждении (вызов вне шагов не нужен: при
    /// снятом взводе работ нет). Модуль сам решает, отчитываться ли (переключатель замера) и как.
    fn report_finished_video_steps(&mut self) {
        let works = self
            .guarded(|backend| backend.drain_video_step_works())
            .unwrap_or_default();
        if works.is_empty() {
            return;
        }
        // Бэкенд говорит один раз на пробуждение, нужны ли ему факты отправленного: не нужны (журнал выключен) —
        // поток их не собирает и бэкенд не зовёт.
        let reporting = self
            .guarded(|backend| backend.wants_video_step_hint_reports())
            .unwrap_or(VideoStepHintReporting::NotWanted);
        let sent = self.adpf.video_steps_finished(&works, reporting);
        // Бэкенд (владелец журнала) узнаёт, что реально отправлено системе. Подсказка выключена — отчётов нет, вызова нет.
        if !sent.is_empty() {
            self.guarded(|backend| backend.note_video_step_hints(&sent));
        }
    }

    /// Не дольше какого срока спать до следующей проверки видеопути. `None` — видеопуть не взведён: будить его
    /// незачем, поток спит до тика (фото-режим не получает лишних пробуждений). Взведённый путь просыпается по
    /// приходу кадра сам; срок нужен лишь работе без события: завершение GPU (короткий опрос) и служебные дела
    /// (заполнитель, хвост стопа, видеофото, потеря потока), для которых хватает редкой проверки.
    pub(super) fn video_wake_interval(&mut self, workload: VideoWorkload) -> Option<Duration> {
        if workload != VideoWorkload::Armed {
            return None;
        }
        let watch = self
            .guarded(|backend| backend.video_gpu_watch())
            .unwrap_or(VideoGpuWatch::NothingInFlight);
        Some(match watch {
            VideoGpuWatch::WorkInFlightPolled => self.config.video_steps.gpu_poll_interval(),
            // События будят поток сами: срок нужен лишь служебной проверке, а не завершению GPU.
            VideoGpuWatch::WorkInFlightEventDriven | VideoGpuWatch::NothingInFlight => {
                self.config.video_steps.step_interval_without_display()
            }
        })
    }

    /// Сколько ждать ящик без показа ради видео: срок проверки, пока видеопуть взведён, иначе без срока (`None`).
    /// Неисправный поток бэкенд не спрашивает: камера для него уже не идёт.
    pub(super) fn video_wait_limit_without_presentation(&mut self) -> Option<Duration> {
        let workload = self.armed_video_workload();
        self.video_wake_interval(workload)
    }

    /// Ответ бэкенда о взведённом видеопути; неисправный поток — `Idle`.
    pub(super) fn armed_video_workload(&mut self) -> VideoWorkload {
        self.guarded(|backend| backend.video_workload())
            .unwrap_or(VideoWorkload::Idle)
    }
}
