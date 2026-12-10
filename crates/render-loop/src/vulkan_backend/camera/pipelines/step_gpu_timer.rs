//! Метки времени GPU стадий шага видео (сессия video 11a): шумодав и выравнивание / ISP и варп / запись в картинку
//! кодера / шаг целиком.
//!
//! У шага видео свой пул меток (не пул кадра экрана): точки кадра экрана и шага не мешают друг другу, а слоты шагов
//! собираются тем же `collect_slot`, что и слоты показа (`fence` слота пройден, ничего не ждём).
//!
//! # Что значат точки
//! Все точки пишутся на `ALL_COMMANDS` (метка ставится, когда ВСЯ предыдущая работа командного буфера прошла):
//! 1. `step-start` — сразу после начала записи шага;
//! 2. `front-done` — после переднего прохода (шумодав и выравнивание; без шумодава — просто передний проход);
//! 3. `isp-done` — после видеоцепочки (VideoFastIsp: ISP, запекание LUT, варп стабилизации);
//! 4. `encoder-done` — после записи копии кадра в картинку кодера (только если копия в шаге была).
//!
//! Что попадает в какой отрезок (честно, без округления в пользу красивой картинки):
//! * отрезок «шумодав и выравнивание» = `step-start → front-done` включает копии, записанные ДО ISP (дубль прошлого
//!   кадра фронтальной камеры, заполнитель вместо спрятанного кадра), и приём RAW из очереди камеры;
//! * отрезок «запись в кодер» = `isp-done → encoder-done` включает работу второй камеры `Dual-Cam`, если она записана
//!   между ними, и ожидание семафора acquire картинки кодера (оно стоит на `COLOR_ATTACHMENT_OUTPUT`, то есть
//!   внутри этого отрезка) — это не чистая работа GPU;
//! * сумма трёх отрезков равна «шагу целиком» (отрезки по построению стыкуются).

use std::time::Duration;

use ash::vk;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampSpans, TimestampStage};

use crate::path_timing::StepGpuSample;

/// Точка «начало шага».
const POINT_STEP_START: &str = "step-start";
/// Точка «передний проход (шумодав, выравнивание) закончен».
const POINT_FRONT_DONE: &str = "front-done";
/// Точка «видеоцепочка (ISP + варп) закончена».
const POINT_ISP_DONE: &str = "isp-done";
/// Точка «копия в картинку кодера записана».
const POINT_ENCODER_DONE: &str = "encoder-done";
const STEP_POINTS: [&str; 4] = [POINT_STEP_START, POINT_FRONT_DONE, POINT_ISP_DONE, POINT_ENCODER_DONE];

/// Какую стадию шага закрывает метка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum StepGpuStage {
    /// Передний проход закончен.
    FrontPass,
    /// Видеоцепочка закончена.
    VideoChain,
    /// Копия в картинку кодера записана.
    EncoderCopy,
}

impl StepGpuStage {
    const fn point_index(self) -> usize {
        match self {
            Self::FrontPass => 1,
            Self::VideoChain => 2,
            Self::EncoderCopy => 3,
        }
    }
}

/// Таймер GPU стадий шагов видео.
pub(in crate::vulkan_backend::camera) struct StepGpuTimer {
    stamps: GpuTimestamps,
    /// Слот шага, в чей командный буфер сейчас пишутся метки (`None` — шаг не идёт: метки кадра экрана не пишутся).
    open_slot: Option<usize>,
}

impl StepGpuTimer {
    /// Таймер на `slots` слотов ресурсов (показ + шаги).
    pub(in crate::vulkan_backend::camera) fn new(
        context: &gpu_vulkan::context::GpuContext,
        slots: usize,
    ) -> Result<Self, GpuError> {
        Ok(Self {
            stamps: GpuTimestamps::new(context, slots, &STEP_POINTS)?,
            open_slot: None,
        })
    }

    /// Начало записи шага: сброс меток слота и первая точка.
    pub(in crate::vulkan_backend::camera) fn begin(&mut self, command_buffer: vk::CommandBuffer, slot: usize) {
        self.open_slot = Some(slot);
        let started = self.stamps.record_reset(command_buffer, slot).and_then(|()| {
            self.stamps
                .record_point(command_buffer, slot, 0, TimestampStage::AllCommandsDone)
        });
        if let Err(error) = started {
            self.fail("начало шага", &error);
            self.open_slot = None;
        }
    }

    /// Метка стадии. Вне шага (кадр экрана, тот же код записи) и для чужого слота — ничего.
    pub(in crate::vulkan_backend::camera) fn mark(
        &mut self,
        command_buffer: vk::CommandBuffer,
        slot: usize,
        stage: StepGpuStage,
    ) {
        if self.open_slot != Some(slot) {
            return;
        }
        if let Err(error) = self.stamps.record_point(
            command_buffer,
            slot,
            stage.point_index(),
            TimestampStage::AllCommandsDone,
        ) {
            self.fail("метка стадии", &error);
        }
    }

    /// Запись шага закончена (сабмит принят или нет): метки больше не пишутся.
    pub(in crate::vulkan_backend::camera) fn end(&mut self) {
        self.open_slot = None;
    }

    /// Собирает метки слота без ожидания: образец есть только у шага, который прошёл и передний проход, и цепочку.
    pub(in crate::vulkan_backend::camera) fn collect(&mut self, slot: usize) -> Option<StepGpuSample> {
        match self.stamps.try_collect(slot) {
            Ok(TimestampCollect::Ready(spans)) => sample_from_spans(&spans),
            Ok(_) => None,
            Err(error) => {
                self.fail("сбор меток", &error);
                None
            }
        }
    }

    fn fail(&mut self, what: &str, error: &GpuError) {
        tracing::warn!(target: "fasticamera::render::step_gpu_timer", %error, "{what}: метки GPU шага видео не записаны");
    }
}

/// Образец стадий из отрезков меток. `None`, если шаг не дошёл до конца видеоцепочки (кадр не обработан).
fn sample_from_spans(spans: &TimestampSpans) -> Option<StepGpuSample> {
    let span_to = |point: &str| {
        spans
            .spans
            .iter()
            .find(|span| span.to == point)
            .map(|span| Duration::from_nanos(span.duration_ns))
    };
    Some(StepGpuSample {
        denoise_align: span_to(POINT_FRONT_DONE)?,
        isp_warp: span_to(POINT_ISP_DONE)?,
        encoder_compose: span_to(POINT_ENCODER_DONE),
        step_total: Duration::from_nanos(spans.total_ns),
    })
}

#[cfg(test)]
mod tests {
    use gpu_vulkan::gpu_timing::TimestampSpan;

    use super::*;

    fn span(from: &'static str, to: &'static str, duration_ns: u64) -> TimestampSpan {
        TimestampSpan { from, to, duration_ns }
    }

    #[test]
    fn a_full_step_gives_all_three_stages_and_they_add_up_to_the_total() {
        let spans = TimestampSpans {
            spans: vec![
                span(POINT_STEP_START, POINT_FRONT_DONE, 2_000_000),
                span(POINT_FRONT_DONE, POINT_ISP_DONE, 3_000_000),
                span(POINT_ISP_DONE, POINT_ENCODER_DONE, 500_000),
            ],
            total_ns: 5_500_000,
        };
        let sample = sample_from_spans(&spans).expect("образец");
        assert_eq!(sample.denoise_align, Duration::from_millis(2));
        assert_eq!(sample.isp_warp, Duration::from_millis(3));
        assert_eq!(sample.encoder_compose, Some(Duration::from_micros(500)));
        assert_eq!(sample.step_total, Duration::from_micros(5_500));
    }

    #[test]
    fn a_step_without_an_encoder_copy_has_no_compose_stage_but_keeps_the_other_two() {
        let spans = TimestampSpans {
            spans: vec![
                span(POINT_STEP_START, POINT_FRONT_DONE, 1_000_000),
                span(POINT_FRONT_DONE, POINT_ISP_DONE, 4_000_000),
            ],
            total_ns: 5_000_000,
        };
        let sample = sample_from_spans(&spans).expect("образец");
        assert_eq!(sample.encoder_compose, None);
        assert_eq!(sample.step_total, Duration::from_millis(5));
    }

    #[test]
    fn a_step_that_never_finished_the_video_chain_gives_no_sample() {
        let only_front = TimestampSpans {
            spans: vec![span(POINT_STEP_START, POINT_FRONT_DONE, 1_000_000)],
            total_ns: 1_000_000,
        };
        assert!(sample_from_spans(&only_front).is_none());
    }
}
