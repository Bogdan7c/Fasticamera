//! Кандидаты временного слоя (сессия 05): схема их ручек и правила сложения на CPU — источник истины
//! для GPU-crate-а `denoise-vulkan` (его шейдеры сверяются с этими правилами паритетом).
//!
//! Семейство — перечисление [`TemporalVariant`], а не флаги: у каждого кандидата свой модуль, свои ручки и своя
//! рамка (кандидат 1 решает по ячейке 2×2 — `run_frame_by_cells`, кандидат 2 по отсчёту — `run_frame`).

pub mod knob;
pub mod neighbourhood_clamp;
pub mod noise_check;

use noise_model::InvalidSignal;

use crate::cell_driver::run_frame_by_cells;
use crate::driver::run_frame;
use crate::driver::{DriverError, FrameInput, FrameResult};
use crate::ledger::FrameDecision;
use crate::memory::TemporalMemory;
use crate::params::TemporalParams;

pub use knob::KnobRange;
pub use neighbourhood_clamp::{
    BoxWidth, ClampKnob, ClampParams, ClampShadowLevel, ClampStrength, CountDropThreshold, InvalidClampKnob,
    NeighbourhoodBox, NeighbourhoodClampRule, ShadowBoxWidth,
};
pub use noise_check::{
    FoldStrength, InvalidNoiseCheckKnob, NoiseCheckKnob, NoiseCheckParams, NoiseCheckRule, ShadowLevel,
    ShadowStrictness, Strictness,
};

/// Вариант временного слоя с его ручками (одна схема для стенда и продукта, DN15).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TemporalVariant {
    /// Кандидат 1: накопление с проверкой отличия по модели шума ([`noise_check`]).
    NoiseModelCheck(NoiseCheckParams),
    /// Кандидат 2: накопление с зажимом памяти к окрестности текущего кадра ([`neighbourhood_clamp`]).
    NeighbourhoodClamp(ClampParams),
}

impl TemporalVariant {
    /// Эталон кадра этого варианта на CPU: исполнить решение учёта (как `run_frame`).
    pub fn run_frame(
        &self,
        decision: &FrameDecision,
        input: FrameInput<'_>,
        memory: Option<&TemporalMemory>,
        params: &TemporalParams,
    ) -> Result<FrameResult, DriverError<InvalidSignal>> {
        match self {
            Self::NoiseModelCheck(knobs) => {
                run_frame_by_cells(decision, input, memory, params, &NoiseCheckRule::new(*knobs))
            }
            Self::NeighbourhoodClamp(knobs) => {
                run_frame(decision, input, memory, params, &NeighbourhoodClampRule::new(*knobs))
            }
        }
    }
}
