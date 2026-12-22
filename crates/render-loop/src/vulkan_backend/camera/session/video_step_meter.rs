//! Измеритель видеопути на шагах видео (сессия video 11a): пробуждения, CPU шага, возраст кадра, видеофото.
//!
//! Владелец записи — сессия камеры: она единственная знает, когда шаг принят очередью GPU. Здесь только обёртки и
//! один счётчик; сами сводки лежат в `PathTimingRecorder` (общий с бэкендом, кодером и потоком).
//!
//! # Что считается «шагом за пробуждение»
//! Принятые сабмиты шагов (`steps.submit` вернул `Ok`), а не итерации цикла: итерация может вернуть кадр камере
//! нетронутым (негодный кадр, сорванный сабмит), и тогда GPU работы не получил. Корзина «0 шагов» — пробуждение, где
//! шаг не понадобился (пустая очередь, нет слота или картинки кодера).

use std::time::Instant;

use raw_frame_stream::RawFrameLease;
use shell_contract::clock::MonotonicNanos;
use shell_contract::time_source::{SystemTimeSource, TimeSource};

use super::super::journal::steps::StepTiming;
use super::super::pipelines::CameraPipelines;
use super::super::video_path::step_ring::StepSlot;
use super::CameraSession;
use super::prepare::frame_identity;
use super::step_cpu_stages::StepStage;
use super::video_step_work_ledger::SubmittedStepFacts;
use crate::backend::{VideoStepFrame, VideoStepHintReport, VideoStepHintReporting, VideoStepWork};

impl CameraSession {
    /// Шаги видео на пробуждении потока: как [`Self::run_armed_video_steps`], плюс итог пробуждения в измеритель
    /// (глубина очереди на входе и число принятых шагов). Без взвода — ничего.
    pub(in crate::vulkan_backend) fn run_video_steps(&mut self, pipelines: &mut CameraPipelines, now: MonotonicNanos) {
        if !self.video_path.is_armed() {
            return;
        }
        let steps_before = self.video_path.steps_submitted_total();
        let queued_at_wake = self.run_armed_video_steps(pipelines, now);
        let submitted = self.video_path.steps_submitted_total().saturating_sub(steps_before);
        self.viewfinder
            .path_timing()
            .note_video_wake(queued_at_wake, usize::try_from(submitted).unwrap_or(usize::MAX));
    }

    /// Шаг для кадра, вышедшего из look-ahead, с замером: сколько кадр прождал в очереди до начала шага и сколько
    /// CPU занял весь шаг (подготовка, запись, сабмит, показ кодеру).
    ///
    /// Возраст кадра — разность двух `Instant` часов порта (приход кадра в хаб потока и старт шага): часы одной шкалы. Метка
    /// сенсора для этого не годится: она на `BOOTTIME` и включает экспозицию. Кадр, прошедший look-ahead
    /// стабилизатора, к шагу заведомо старше на глубину окна — это свойство задержки стабилизации, а не потеря.
    pub(super) fn record_and_submit_step(
        &mut self,
        pipelines: &mut CameraPipelines,
        slot: StepSlot,
        lease: RawFrameLease,
        now: MonotonicNanos,
    ) {
        // Замер CPU шага — настоящие часы.
        let started = Instant::now();
        // Начало шага для подсказки системе — настоящие часы (это отчёт ОС о работе) и часы шага, а не пробуждения: за
        // одно пробуждение идёт несколько шагов. Часы не прочитались — берём момент пробуждения (шаг не должен остаться
        // без отчёта из-за сбоя часов).
        let started_at = SystemTimeSource.monotonic().unwrap_or(now);
        let camera_frame_period = lease.passport().stream.frame_rate.frame_duration().as_duration();
        // Кадр шага: ключ для поздних фактов (время GPU, подсказка системе); лизинг уходит в тело шага.
        let identity = frame_identity(&lease);
        let step_frame = VideoStepFrame {
            sequence: identity.sequence,
            sensor_timestamp_ns: identity.sensor_timestamp_nanos,
        };
        let timing = std::sync::Arc::clone(self.viewfinder.path_timing());
        // `arrived_at` — момент часов порта (его ставит хаб потока), значит и «сейчас» здесь порт.
        let frame_wait = self.time.instant().saturating_duration_since(lease.arrived_at());
        timing.record_frame_wait_at_step_start(frame_wait);
        let steps_before = self.video_path.steps_submitted_total();
        // Секундомер стадий идёт внутри окна `cpu` ниже (его часы стартуют позже `started`), поэтому сумма стадий не
        // больше `cpu_ns` основы; слой выключен — секундомер пустой и часов не читает.
        let mut stopwatch = self.step_stopwatch();
        let journal_facts = self.record_and_submit_step_stages(pipelines, slot, lease, now, &mut stopwatch);
        // Хвост шага после тела (учёт отправки и постановка показов кодеру, выход из тела).
        stopwatch.lap(StepStage::Finish);
        let cpu = started.elapsed();
        timing.record_step_cpu(cpu);
        // Журнал «чёрного ящика» получает значения этого шага отдельно от агрегатов измерителя (они записей на кадр не
        // хранят): шаг, дошедший до исхода сабмита, — запись `video_step`.
        if let Some(facts) = journal_facts {
            self.viewfinder
                .journal_mut()
                .note_step(facts, StepTiming { wait: frame_wait, cpu });
            // Слой «Скорость и кодер»: процессор шага по стадиям — в тот же момент, с тем же ключом.
            self.journal_step_cpu(facts, stopwatch);
        }
        // Факты шага запоминаются только для ПРИНЯТОГО сабмита: у сорванного шага меток GPU не будет.
        if self.video_path.steps_submitted_total() > steps_before {
            self.video_step_works.note_step_submitted(
                slot.resource_slot,
                SubmittedStepFacts {
                    frame: step_frame,
                    started_at,
                    cpu,
                    camera_frame_period,
                },
            );
        }
    }

    /// Вычерпывает работы шагов видео, чьи метки GPU собраны (для подсказки системе; см. `VideoStepWorkLedger`).
    pub(in crate::vulkan_backend) fn drain_video_step_works(&mut self) -> Vec<VideoStepWork> {
        self.video_step_works.drain_completed()
    }

    /// Нужны ли журналу отчёты подсказки системе: только при включённом слое «Скорость и кодер» (E13).
    pub(in crate::vulkan_backend) fn video_step_hint_reporting(&self) -> VideoStepHintReporting {
        if self.viewfinder.journal().is_speed_encoder_active() {
            VideoStepHintReporting::Wanted
        } else {
            VideoStepHintReporting::NotWanted
        }
    }

    /// Отчёты, которые поток рендера реально отправил системе подсказкой: в журнал «чёрного ящика» (только наблюдение).
    pub(in crate::vulkan_backend) fn note_video_step_hints(&self, reports: &[VideoStepHintReport]) {
        let journal = self.viewfinder.journal();
        for report in reports {
            journal.note_video_step_hint(report);
        }
    }

    /// Опрос видеофото с замером (только при взведённом пути: без него опрос — пустой вызов, и нули в сводке
    /// скрыли бы настоящую стоимость). В замер входит и старт фото, ждавшего полного кадра: он тоже на потоке рендера.
    pub(super) fn poll_video_still_measured(&mut self, pipelines: &CameraPipelines) {
        let started = Instant::now();
        // Фото, заказавшее полный кадр, стартует здесь: шаги прошлого пробуждения уже приняты или откатаны.
        self.video_path
            .advance_pending_still(pipelines, &self.gpu_done, self.time.instant());
        self.video_path.poll_still();
        if self.video_path.is_armed() {
            self.viewfinder.path_timing().record_poll_still(started.elapsed());
        }
    }
}
