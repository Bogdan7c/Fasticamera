//! Сроки снятия видеопути: единственный источник чисел для рендера и для тех, кто ждёт завершения снятия.
//!
//! Снятие взвода идёт двумя этапами подряд (`vulkan_backend::camera::video_path::teardown::TeardownStage`):
//! (1) кодер дописывает хвост стопа — не дольше [`VIDEO_STOP_TAIL_STALL`]; (2) кольцо шагов видео простаивает на GPU —
//! не дольше [`VIDEO_STEP_DRAIN_TIMEOUT`]. Приложение после принятого `Disarm` ждёт фазы `Disarmed` и обязано ждать
//! не меньше худшего случая ([`VIDEO_TEARDOWN_WORST_CASE`]), иначе оно сочтёт нормальное, но долгое снятие сбоем.
//! Раньше эту сумму приложение хранило числом `2500 мс`, переписанным руками: поменяли срок в рендере — и приложение
//! молча отставало. Теперь оба берут числа отсюда (тот же приём, что у [`super::VIDEO_STEP_SLOTS`]).

use std::time::Duration;

/// Сколько ждать кадра границы стопа: дольше — хвост завис, кодер отключается по сроку (счётчик).
pub const VIDEO_STOP_TAIL_STALL: Duration = Duration::from_millis(200);

/// Сколько ждать завершения шагов видео на GPU при снятии взвода и отключении кодера. По истечении — учтённая утечка
/// объектов кольца, но поток рендера не стоит.
pub const VIDEO_STEP_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Самое долгое нормальное снятие видеопути: хвост стопа и затем простой шагов (этапы идут один за другим).
pub const VIDEO_TEARDOWN_WORST_CASE: Duration = VIDEO_STOP_TAIL_STALL.saturating_add(VIDEO_STEP_DRAIN_TIMEOUT);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worst_case_is_the_tail_followed_by_the_step_drain() {
        assert_eq!(VIDEO_TEARDOWN_WORST_CASE, Duration::from_millis(2_200));
        assert!(VIDEO_TEARDOWN_WORST_CASE > VIDEO_STEP_DRAIN_TIMEOUT);
        assert!(VIDEO_TEARDOWN_WORST_CASE > VIDEO_STOP_TAIL_STALL);
    }
}
