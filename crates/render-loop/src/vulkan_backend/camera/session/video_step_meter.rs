//! Измеритель видеопути на шагах видео (сессия video 11a): пробуждения, CPU шага, возраст кадра, видеофото.
//!
//! Владелец записи — сессия камеры: она единственная знает, когда шаг принят очередью GPU. Здесь только обёртки и
//! один счётчик; сами сводки лежат в `PathTimingRecorder` (общий с бэкендом, кодером и потоком).
//!
//! # Что считается «шагом за пробуждение»
//! Принятые сабмиты шагов (`steps.submit` вернул `Ok`), а не итерации цикла: итерация может вернуть кадр камере
//! нетронутым (негодный кадр, сорванный сабмит), и тогда GPU работы не получил. Считается отдельно для двух мест
//! вызова (`VideoWakeSite`): нулевая корзина «в кадре экрана» (кадры уже вычерпал первый вызов) иначе затёрла бы
//! картину вызова потока.

use std::time::Instant;

use raw_frame_stream::RawFrameLease;
use shell_contract::clock::MonotonicNanos;

use super::super::pipelines::CameraPipelines;
use super::super::video_path::step_ring::StepSlot;
use super::CameraSession;
use crate::path_timing::VideoWakeSite;

impl CameraSession {
    /// Шаги видео на пробуждении потока: как [`Self::run_armed_video_steps`], плюс итог пробуждения в измеритель
    /// (глубина очереди на входе и число принятых шагов). Без взвода — ничего.
    pub(in crate::vulkan_backend) fn run_video_steps(
        &mut self,
        pipelines: &mut CameraPipelines,
        now: MonotonicNanos,
        site: VideoWakeSite,
    ) {
        if !self.video_path.is_armed() {
            return;
        }
        let steps_before = self.video_path.steps_submitted_total();
        let queued_at_wake = self.run_armed_video_steps(pipelines, now);
        let submitted = self.video_path.steps_submitted_total().saturating_sub(steps_before);
        self.viewfinder.path_timing().note_video_wake(
            site,
            queued_at_wake,
            usize::try_from(submitted).unwrap_or(usize::MAX),
        );
    }

    /// Шаг для кадра, вышедшего из look-ahead, с замером: сколько кадр прождал в очереди до начала шага и сколько
    /// CPU занял весь шаг (подготовка, запись, сабмит, показ кодеру).
    ///
    /// Возраст кадра — разность двух `Instant` (приход кадра в хаб потока и старт шага): часы одной шкалы. Метка
    /// сенсора для этого не годится: она на `BOOTTIME` и включает экспозицию. Кадр, прошедший look-ahead
    /// стабилизатора, к шагу заведомо старше на глубину окна — это свойство задержки стабилизации, а не потеря.
    pub(super) fn record_and_submit_step(
        &mut self,
        pipelines: &mut CameraPipelines,
        slot: StepSlot,
        lease: RawFrameLease,
        now: MonotonicNanos,
    ) {
        let started = Instant::now();
        let timing = std::sync::Arc::clone(self.viewfinder.path_timing());
        timing.record_frame_wait_at_step_start(started.saturating_duration_since(lease.arrived_at()));
        self.record_and_submit_step_stages(pipelines, slot, lease, now);
        timing.record_step_cpu(started.elapsed());
    }

    /// Опрос видеофото с замером (только при взведённом пути: без него опрос — пустой вызов, и нули в сводке
    /// скрыли бы настоящую стоимость).
    pub(super) fn poll_video_still_measured(&mut self, pipelines: &CameraPipelines) {
        // Фото, заказавшее полный кадр, стартует здесь: шаги прошлого пробуждения уже приняты или откатаны.
        self.video_path.advance_pending_still(pipelines, Instant::now());
        if !self.video_path.is_armed() {
            self.video_path.poll_still();
            return;
        }
        let started = Instant::now();
        self.video_path.poll_still();
        self.viewfinder.path_timing().record_poll_still(started.elapsed());
    }
}
