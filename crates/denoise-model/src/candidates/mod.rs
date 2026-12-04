//! Временной слой шумодава: схема ручек и правила сложения на CPU — источник истины
//! для GPU-crate-а `denoise-vulkan` (его шейдеры сверяются с этими правилами паритетом).
//!
//! Семейство — перечисление [`TemporalVariant`]. Единственный выбранный вариант продукта и стенда —
//! [`TemporalVariant::NoiseModelCheck`] (ячейки 2×2, `run_frame_by_cells`).

pub mod knob;
pub mod noise_check;

use noise_model::InvalidSignal;

use crate::cell_driver::run_frame_by_cells;
use crate::driver::{DriverError, FrameInput, FrameResult};
use crate::ledger::FrameDecision;
use crate::memory::TemporalMemory;
use crate::params::TemporalParams;

pub use knob::KnobRange;
pub use noise_check::{
    FoldStrength, InvalidNoiseCheckKnob, NoiseCheckKnob, NoiseCheckParams, NoiseCheckRule, ShadowLevel,
    ShadowStrictness, Strictness,
};

/// Вариант временного слоя с его ручками (одна схема для стенда и продукта, DN15).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TemporalVariant {
    /// Накопление с проверкой отличия по модели шума ([`noise_check`]).
    NoiseModelCheck(NoiseCheckParams),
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
        }
    }
}
