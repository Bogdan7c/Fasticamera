//! Сторож «за прогон работы не создан ни один пайплайн» (сессия 04a, находка аудита S2-02).
//!
//! Компиляция пайплайна на Adreno — 145–180 мс остановки (`saturation_bench.md`, 16a). Попала она в прогрев или окно
//! замера — цена кадра в строке уже не цена работы. Источников счёта два:
//! * собственный счёт работы — у видоискателя это кэш вариантов шейдера ISP (`variant_stats().created_in_frame`):
//!   точное число созданных вариантов;
//! * ЧИСТЫЙ прирост живых `VkPipeline` контекста между «работа собрана» и «прогон и дозавершение закончены» — у ВСЕХ
//!   работ (V4, снимок, приборы, показ). Чистый: пайплайн, созданный и уничтоженный внутри прогона, он не увидит; кэш,
//!   который копит пайплайны (так устроены варианты), увидит.
//!
//! Строке достаётся большее из двух: сторож не должен молчать из-за того, что один источник чего-то не видит.

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::live_objects::LiveObjectKind;

/// Снимок числа живых пайплайнов контекста сразу после сборки работы (до прогона стенда).
pub(super) struct PipelineWatch {
    live_after_build: usize,
}

impl PipelineWatch {
    /// Запоминает число живых пайплайнов: всё, что работа создала в конструкторе, — законно и сюда входит.
    pub(super) fn after_build(context: &GpuContext) -> Self {
        Self {
            live_after_build: context.live_objects().count(LiveObjectKind::Pipeline),
        }
    }

    /// Сколько пайплайнов создано за прогон: большее из собственного счёта работы (`work_own`, если работа его ведёт) и
    /// чистого прироста живых пайплайнов контекста. Звать ПОСЛЕ прогона и `finish()`, ДО освобождения работы.
    pub(super) fn created_during_run(&self, context: &GpuContext, work_own: Option<u64>) -> u64 {
        let live_now = context.live_objects().count(LiveObjectKind::Pipeline);
        combine(work_own, self.live_after_build, live_now)
    }
}

/// Правило свёртки двух источников (чистая функция — проверяется без GPU).
fn combine(work_own: Option<u64>, live_after_build: usize, live_now: usize) -> u64 {
    let net_growth = u64::try_from(live_now.saturating_sub(live_after_build)).unwrap_or(u64::MAX);
    work_own.map_or(net_growth, |own| own.max(net_growth))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_growth_is_counted_for_works_without_their_own_counter() {
        assert_eq!(combine(None, 13, 13), 0, "прогон без новых пайплайнов");
        assert_eq!(combine(None, 13, 15), 2, "два пайплайна прибавилось за прогон");
        assert_eq!(
            combine(None, 13, 11),
            0,
            "пайплайны, уничтоженные за прогон, — не созданные (чистый прирост не уходит в минус)"
        );
    }

    #[test]
    fn the_larger_of_the_work_counter_and_the_net_growth_wins() {
        assert_eq!(
            combine(Some(1), 13, 13),
            1,
            "кэш вариантов насчитал компиляцию — сторож её не теряет"
        );
        assert_eq!(
            combine(Some(0), 13, 14),
            1,
            "работа своего пайплайна не создавала, а контекст вырос"
        );
        assert_eq!(combine(Some(0), 13, 13), 0);
    }
}
