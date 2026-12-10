//! Часы шагов видео внутри тика показа.
//!
//! Шаги видео (заполнитель переворота, срок хвоста стопа, якорь живого кадра) сравнивают «сейчас» с моментами, когда
//! что-то случилось. Эти моменты берутся с РЕАЛЬНЫХ монотонных часов (так зовёт шаги и поток рендера перед тиком), а
//! `expected_present` кадра — это БУДУЩЕЕ время показа: подмена одного другим сдвигала бы якорь заполнителя на
//! 1–2 периода вперёд, и слоты заполнителя ложились бы на метки кадров новой камеры. Поэтому в бою шаги видео всегда
//! идут по реальным часам; единственное исключение — тестовый режим, где «сейчас» нарочно синтетическое.

use shell_contract::clock::MonotonicNanos;

use super::timing::read_monotonic_clock;
use crate::backend::FrameTiming;

/// Откуда шаги видео внутри тика показа берут «сейчас».
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VideoStepClock {
    /// Реальные монотонные часы (бой).
    #[default]
    Monotonic,
    /// Тесты: «сейчас» — `expected_present` кадра стенда. Позволяет моделировать секунды переворота без сна.
    #[cfg(feature = "test-support")]
    SimulatedByFrameTiming,
}

impl VideoStepClock {
    /// «Сейчас» для шагов видео этого тика. `None` — реальные часы не прочитались (сбой уже в логе): шаги этого
    /// тика откладываются, кадры ждут в очереди видоискателя до следующего пробуждения.
    pub(in crate::vulkan_backend) fn now(self, timing: &FrameTiming) -> Option<MonotonicNanos> {
        match self {
            Self::Monotonic => {
                let _ = timing;
                read_monotonic_clock()
            }
            #[cfg(feature = "test-support")]
            Self::SimulatedByFrameTiming => Some(timing.target.expected_present),
        }
    }
}
