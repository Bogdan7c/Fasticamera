//! Секундомер стадий процессора шага видео для записи `video_step_cpu` слоя «Скорость и кодер».
//!
//! # Границы стадий (кто что считает)
//! Тело шага — `video_steps::record_and_submit_step_stages`; секундомер «ходит» по нему кругами ([`StepStopwatch::lap`]):
//! круг относится к стадии, названной при его закрытии, и начинается там, где закрылся предыдущий.
//!
//! | стадия     | что входит                                                                                       |
//! |------------|---------------------------------------------------------------------------------------------------|
//! | `Collect`  | сбор прошлого слота шага (`collect_step_slot_if_due`: метки GPU, статистика, возврат лизингов)   |
//! | `Prepare`  | подготовка кадра (`prepare_isp_new`: параметры, импорт буфера, геометрия, переход)               |
//! | `Record`   | начало записи, шумодав, удержание, ISP/хвост цепочки, вторая камера                              |
//! | `Encoder`  | картинки кодера: запись до ISP, выбор маршрута записи, завершение записи в кодер (сумма кусков)  |
//! | `Submit`   | `vkQueueSubmit` шага                                                                              |
//! | `Finish`   | учёт после отправки и постановка показов кодеру (до выхода из тела шага)                         |
//!
//! Склейка между стадиями (переход, сборка сабмита) стадии не принадлежит: [`StepStopwatch::skip_unmarked`] сбрасывает
//! круг без записи. Поэтому сумма стадий не больше длительности шага `cpu_ns` основы (E20: её мерка прежняя), а
//! остаток — неразмеченная склейка.
//!
//! # Выключенный слой
//! Секундомер создаётся один раз на шаг и только при включённом слое ([`StepStopwatch::running`]); выключенный —
//! пустышка: часы не читаются вовсе (E13).

use std::time::Instant;

use super::super::journal::speed::{StepCpuStages, StepQueueState};
use super::super::journal::steps::StepJournalFacts;
use super::CameraSession;

/// Стадия шага, которой принадлежит закрываемый круг секундомера (смысл — в документации модуля).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StepStage {
    Collect,
    Prepare,
    Record,
    Encoder,
    Submit,
    Finish,
}

/// Состояние секундомера: выключен или идёт.
#[derive(Debug)]
enum Stopwatch {
    /// Слой выключен: ни одного чтения часов.
    Off,
    /// Круг начался в `lap_started`; `spent` — накопленное по стадиям.
    Running { lap_started: Instant, spent: StepCpuStages },
}

/// Секундомер стадий одного шага (см. модуль).
#[derive(Debug)]
pub(super) struct StepStopwatch {
    state: Stopwatch,
}

impl StepStopwatch {
    /// Слой выключен: секундомер-пустышка.
    pub(super) fn off() -> Self {
        Self { state: Stopwatch::Off }
    }

    /// Слой включён: первый круг начинается сейчас.
    pub(super) fn running() -> Self {
        Self {
            state: Stopwatch::Running {
                lap_started: Instant::now(),
                spent: StepCpuStages::default(),
            },
        }
    }

    /// Закрывает круг: всё время с прошлого закрытия (или старта) относится к `stage`.
    pub(super) fn lap(&mut self, stage: StepStage) {
        let Stopwatch::Running { lap_started, spent } = &mut self.state else {
            return;
        };
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(*lap_started);
        *lap_started = now;
        let slot = match stage {
            StepStage::Collect => &mut spent.collect,
            StepStage::Prepare => &mut spent.prepare,
            StepStage::Record => &mut spent.record,
            StepStage::Encoder => &mut spent.encoder,
            StepStage::Submit => &mut spent.submit,
            StepStage::Finish => &mut spent.finish,
        };
        *slot = slot.saturating_add(elapsed);
    }

    /// Начинает новый круг, не относя прошедшее время ни к одной стадии (неразмеченная склейка шага).
    pub(super) fn skip_unmarked(&mut self) {
        if let Stopwatch::Running { lap_started, .. } = &mut self.state {
            *lap_started = Instant::now();
        }
    }

    /// Накопленное по стадиям; `None` — секундомер был выключен.
    pub(super) fn into_stages(self) -> Option<StepCpuStages> {
        match self.state {
            Stopwatch::Off => None,
            Stopwatch::Running { spent, .. } => Some(spent),
        }
    }
}

impl CameraSession {
    /// Секундомер стадий для шага: идёт только при включённом слое «Скорость и кодер» (одна проверка на шаг, E13).
    pub(super) fn step_stopwatch(&self) -> StepStopwatch {
        if self.viewfinder.journal().is_speed_encoder_active() {
            StepStopwatch::running()
        } else {
            StepStopwatch::off()
        }
    }

    /// Шаг дошёл до исхода сабмита: запись `video_step_cpu` рядом с записью основы `video_step` (тот же момент и ключ).
    /// Секундомер-пустышка (слой выключен) ничего не отдаёт и очередь не читает.
    pub(super) fn journal_step_cpu(&self, step: StepJournalFacts, stopwatch: StepStopwatch) {
        let Some(stages) = stopwatch.into_stages() else {
            return;
        };
        let journal = self.viewfinder.journal();
        let encoder = self.video_path.armed().and_then(|armed| armed.encoder.as_ref());
        let queue = StepQueueState {
            queued_frames: journal.queue_depth_at_wake(),
            encoder_images_in_flight: encoder.map_or(0, |encoder| encoder.pending_present_count()),
            encoder_images_held: encoder.map_or(0, |encoder| encoder.reserved_image_count()),
        };
        journal.note_step_cpu(step, stages, queue);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Пауза, которую секундомер обязан увидеть (сон гарантирует «не меньше»).
    const PAUSE: Duration = Duration::from_millis(3);

    #[test]
    fn a_disabled_stopwatch_reports_nothing() {
        let mut stopwatch = StepStopwatch::off();
        stopwatch.lap(StepStage::Prepare);
        stopwatch.skip_unmarked();
        assert!(stopwatch.into_stages().is_none(), "выключенный слой не даёт стадий");
    }

    #[test]
    fn a_lap_goes_to_the_stage_named_when_it_closes_and_other_stages_stay_zero() {
        let mut stopwatch = StepStopwatch::running();
        std::thread::sleep(PAUSE);
        stopwatch.lap(StepStage::Record);
        let stages = stopwatch.into_stages().expect("слой включён");
        assert!(stages.record >= PAUSE, "пауза попала в запись: {stages:?}");
        assert_eq!(
            [
                stages.collect,
                stages.prepare,
                stages.encoder,
                stages.submit,
                stages.finish
            ],
            [Duration::ZERO; 5],
            "остальные стадии не названы и остаются нулём"
        );
    }

    #[test]
    fn the_encoder_stage_is_the_sum_of_its_pieces_and_skipped_glue_belongs_to_no_stage() {
        let total_started = Instant::now();
        let mut stopwatch = StepStopwatch::running();
        std::thread::sleep(PAUSE);
        stopwatch.lap(StepStage::Encoder);
        // Склейка: пауза между стадиями никому не принадлежит.
        std::thread::sleep(PAUSE * 4);
        stopwatch.skip_unmarked();
        std::thread::sleep(PAUSE);
        stopwatch.lap(StepStage::Encoder);
        let total = total_started.elapsed();
        let stages = stopwatch.into_stages().expect("слой включён");
        assert!(stages.encoder >= PAUSE * 2, "два куска сложены: {stages:?}");
        // Всё время шага = стадия + склейка (не меньше четырёх пауз): склейка в стадию не попала при любой нагрузке.
        assert!(
            stages.encoder + PAUSE * 4 <= total,
            "склейка не вошла в стадию: стадия {:?}, всего {total:?}",
            stages.encoder
        );
    }
}
