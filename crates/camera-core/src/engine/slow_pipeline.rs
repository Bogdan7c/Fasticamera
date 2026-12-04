//! Отслеживание длинной выдержки в очереди HAL для мгновенного отклика превью (сессия 08e).
//!
//! Camera2/CamX держит в конвейере несколько поставленных вперёд повторяющихся запросов (обычно 4–6).
//! Когда человек стоял на длинной выдержке (например `1 s`) и резко вернулся к авто или к короткой
//! выдержке (`1/60 s`, `1/1000 s`), без сброса очереди придётся дожидаться завершения всех уже стоящих
//! в HAL длинных кадров (3–6 секунд «зависшего» превью).
//!
//! Этот модуль решает ровно одну задачу: помнит самую длинную выдержку, которая могла ещё остаться в
//! очереди сенсора, честно уменьшает её после естественного протекания конвейера быстрыми кадрами и
//! подсказывает движку, когда нужно вызвать `abort_captures()` перед новым повторяющимся запросом.

use std::time::Duration;

use crate::request_controls::ExposurePlan;

/// Порог «длинной выдержки», начиная с которой застрявшие в HAL кадры заметно тормозят превью.
/// Короче `120 мс` (~`1/8 с`) конвейер протекает сам быстрее паузы перезапуска `abortCaptures`.
const SLOW_SHUTTER_FLUSH_THRESHOLD: Duration = Duration::from_millis(120);

/// Сколько подряд быстрых завершённых кадров означают, что конвейер полностью протёк и прежних
/// длинных запросов в очереди сенсора точно не осталось.
const PIPELINE_DRAIN_FRAMES: u8 = 6;

/// Состояние конвейера длинной выдержки внутри одной активной сессии (`LiveSession`).
#[derive(Debug, Clone, Default)]
pub(super) struct SlowShutterPipeline {
    max_inflight_exposure: Option<Duration>,
    consecutive_fast_frames: u8,
}

impl SlowShutterPipeline {
    /// Нужен ли срочный сброс очереди HAL (`abort_captures`) перед постановкой `next`?
    ///
    /// Сбрасываем только если в конвейере ещё может стоять запрос длиннее порога (`>= 120 мс`), а
    /// новый план стал заметно быстрее (авторежим или выдержка короче минимум вдвое). Плавное
    /// удлинение выдержки и мелкие соседние шаги идут без сброса и не рвут поток зря.
    pub(super) fn should_flush_for(&self, next: ExposurePlan) -> bool {
        let Some(inflight) = self.max_inflight_exposure else {
            return false;
        };
        if inflight < SLOW_SHUTTER_FLUSH_THRESHOLD {
            return false;
        }
        match next {
            ExposurePlan::VendorAuto { .. } => true,
            ExposurePlan::Sensor { exposure_time, .. } => exposure_time.duration().saturating_mul(2) <= inflight,
        }
    }

    /// Фиксирует успешный `abort_captures`: старая очередь очищена, конвейер ждёт только новый план.
    pub(super) fn note_flushed(&mut self, next: ExposurePlan) {
        self.max_inflight_exposure = exposure_of(next);
        self.consecutive_fast_frames = 0;
    }

    /// Фиксирует постановку нового повторяющегося запроса (без сброса очереди).
    pub(super) fn note_submitted(&mut self, submitted: ExposurePlan) {
        let Some(exposure) = exposure_of(submitted) else {
            return;
        };
        self.max_inflight_exposure = Some(match self.max_inflight_exposure {
            Some(prev) => prev.max(exposure),
            None => exposure,
        });
        if exposure >= SLOW_SHUTTER_FLUSH_THRESHOLD {
            self.consecutive_fast_frames = 0;
        }
    }

    /// Учитывает завершение кадра повторяющегося запроса: после достаточной серии быстрых кадров
    /// (без длинных) верхняя оценка застрявшей в очереди выдержки опускается до текущего плана.
    pub(super) fn observe_completed(
        &mut self,
        completed_exposure: Option<Duration>,
        current_repeating: Option<ExposurePlan>,
    ) {
        let Some(exposure) = completed_exposure else {
            return;
        };
        if exposure < SLOW_SHUTTER_FLUSH_THRESHOLD {
            self.consecutive_fast_frames = self.consecutive_fast_frames.saturating_add(1);
            if self.consecutive_fast_frames >= PIPELINE_DRAIN_FRAMES {
                self.max_inflight_exposure = current_repeating.and_then(exposure_of);
            }
        } else {
            self.consecutive_fast_frames = 0;
        }
    }

    /// Сбрасывает отслеживание (при намеренной остановке повторяющегося запроса).
    pub(super) fn reset(&mut self) {
        self.max_inflight_exposure = None;
        self.consecutive_fast_frames = 0;
    }
}

fn exposure_of(plan: ExposurePlan) -> Option<Duration> {
    match plan {
        ExposurePlan::VendorAuto { .. } => None,
        ExposurePlan::Sensor { exposure_time, .. } => Some(exposure_time.duration()),
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::control::{ExposureTime, Iso};
    use camera_contract::three_a::AeAfLock;

    use super::*;

    fn sensor_plan(ms: u64) -> ExposurePlan {
        ExposurePlan::Sensor {
            exposure_time: ExposureTime::new(Duration::from_millis(ms)).expect("выдержка"),
            iso: Iso::new(400).expect("ISO"),
        }
    }

    fn auto_plan() -> ExposurePlan {
        ExposurePlan::VendorAuto {
            compensation_steps: 0,
            lock: AeAfLock::Unlocked,
            region: None,
        }
    }

    #[test]
    fn flushes_when_returning_from_one_second_to_auto_or_fast_shutter() {
        let mut pipeline = SlowShutterPipeline::default();
        pipeline.note_submitted(sensor_plan(1_000));

        assert!(pipeline.should_flush_for(auto_plan()));
        assert!(pipeline.should_flush_for(sensor_plan(16)));
    }

    #[test]
    fn stepped_shortening_flushes_on_halving_steps_and_updates_baseline() {
        let mut pipeline = SlowShutterPipeline::default();
        pipeline.note_submitted(sensor_plan(1_000));

        // 1000 -> 800 -> 600: ещё меньше порога x2, очередь не сбрасывается.
        assert!(!pipeline.should_flush_for(sensor_plan(800)));
        pipeline.note_submitted(sensor_plan(800));
        assert!(!pipeline.should_flush_for(sensor_plan(600)));
        pipeline.note_submitted(sensor_plan(600));

        // 500 <= 1000 / 2 -> сброс и база становится 500 мс.
        assert!(pipeline.should_flush_for(sensor_plan(500)));
        pipeline.note_flushed(sensor_plan(500));

        // Повторный сброс для 250 <= 500 / 2.
        assert!(!pipeline.should_flush_for(sensor_plan(300)));
        assert!(pipeline.should_flush_for(sensor_plan(250)));
    }

    #[test]
    fn skips_flush_for_fast_transitions_and_lengthening_shutter() {
        let mut pipeline = SlowShutterPipeline::default();
        pipeline.note_submitted(sensor_plan(16));
        assert!(!pipeline.should_flush_for(sensor_plan(1)));
        assert!(!pipeline.should_flush_for(auto_plan()));

        // Удлинение с короткой выдержки до 1 с не сбрасывает поток.
        assert!(!pipeline.should_flush_for(sensor_plan(1_000)));
    }

    #[test]
    fn natural_drain_of_six_fast_frames_clears_old_slow_exposure() {
        let mut pipeline = SlowShutterPipeline::default();
        pipeline.note_submitted(sensor_plan(1_000));
        pipeline.note_submitted(sensor_plan(100));

        // Пока 6 быстрых кадров не прошли, сброс на ещё более короткую ещё нужен.
        for _ in 0..5 {
            pipeline.observe_completed(Some(Duration::from_millis(16)), Some(sensor_plan(100)));
            assert!(pipeline.should_flush_for(sensor_plan(16)));
        }

        // Шестой быстрый кадр подтверждает, что очередь протекла до 100 мс (< 120 мс).
        pipeline.observe_completed(Some(Duration::from_millis(16)), Some(sensor_plan(100)));
        assert!(!pipeline.should_flush_for(sensor_plan(16)));
    }

    #[test]
    fn slow_completion_resets_fast_drain_counter() {
        let mut pipeline = SlowShutterPipeline::default();
        pipeline.note_submitted(sensor_plan(1_000));

        for _ in 0..5 {
            pipeline.observe_completed(Some(Duration::from_millis(16)), Some(sensor_plan(100)));
        }
        pipeline.observe_completed(Some(Duration::from_millis(500)), Some(sensor_plan(100)));
        for _ in 0..5 {
            pipeline.observe_completed(Some(Duration::from_millis(16)), Some(sensor_plan(100)));
            assert!(pipeline.should_flush_for(sensor_plan(16)));
        }
        pipeline.observe_completed(Some(Duration::from_millis(16)), Some(sensor_plan(100)));
        assert!(!pipeline.should_flush_for(sensor_plan(16)));
    }

    #[test]
    fn flush_note_and_reset_clear_backlog_for_auto_plan() {
        let mut pipeline = SlowShutterPipeline::default();
        pipeline.note_submitted(sensor_plan(1_000));
        assert!(pipeline.should_flush_for(auto_plan()));

        pipeline.note_flushed(auto_plan());
        assert!(!pipeline.should_flush_for(sensor_plan(16)));

        pipeline.note_submitted(sensor_plan(1_000));
        pipeline.reset();
        assert!(!pipeline.should_flush_for(auto_plan()));
    }
}
