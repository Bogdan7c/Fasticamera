//! Рамка сложения по ЯЧЕЙКАМ 2×2 — для кандидатов, которые решают по всей ячейке мозаики сразу
//! (кандидат 1 «проверка по модели шума» считает одну статистику χ² по четырём цветам ячейки).
//!
//! # Ячейка
//! Ячейки идут от угла ПЛОСКОСТИ: ячейка `(cx, cy)` — отсчёты `(2cx + dx, 2cy + dy)`, `dx, dy ∈ {0, 1}`,
//! порядок в массиве — по строкам: `[(0,0), (1,0), (0,1), (1,1)]` ([`CellSlot`]). Так же режет кадр
//! шейдер GPU-crate-а (одна нить — одна ячейка). У плоскости нечётного размера крайние ячейки
//! неполные: отсутствующие отсчёты — `None`, правило обязано вернуть `None` ровно там же.
//!
//! Цвета и каналы модели шума отсчётов берутся, как и в рамке по строкам, от координат БУФЕРА
//! (`SampleContext::colour`, `SampleContext::quad`): ячейка плоскости при нечётном угле — это не
//! квадрат 2×2 буфера, но в ней всё равно ровно по одному отсчёту каждой позиции квадрата.
//!
//! Всё остальное (начало памяти, запись памяти, метки насыщения, проверки инвариантов итога) — то же,
//! что у [`crate::driver::run_frame`]: обе рамки делят один код ([`crate::driver`]).

use crate::driver::{
    CheckedDecision, DriverError, FoldFrame, FoldedPlanes, FrameInput, FrameResult, RuleViolation, checked_decision,
    restart,
};
use crate::ledger::{FoldPlan, FrameDecision};
use crate::memory::TemporalMemory;
use crate::params::TemporalParams;
use crate::rule::{FoldedSample, SampleContext};

/// Место отсчёта в ячейке 2×2 плоскости.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CellSlot {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl CellSlot {
    /// Все места по строкам (порядок массивов ячейки).
    pub const ALL: [Self; 4] = [Self::TopLeft, Self::TopRight, Self::BottomLeft, Self::BottomRight];

    /// Сдвиг от угла ячейки `(dx, dy)`.
    pub const fn offset(self) -> (u32, u32) {
        match self {
            Self::TopLeft => (0, 0),
            Self::TopRight => (1, 0),
            Self::BottomLeft => (0, 1),
            Self::BottomRight => (1, 1),
        }
    }

    /// Индекс в массивах ячейки.
    pub const fn index(self) -> usize {
        match self {
            Self::TopLeft => 0,
            Self::TopRight => 1,
            Self::BottomLeft => 2,
            Self::BottomRight => 3,
        }
    }
}

/// Что правило видит о ячейке: контексты её отсчётов (`None` — отсчёт за краем плоскости).
#[derive(Debug, Clone, Copy)]
pub struct CellContext<'a> {
    pub samples: [Option<SampleContext<'a>>; 4],
}

/// Итог ячейки: по отсчёту на место (`None` — ровно там, где отсчёта нет).
pub type CellFold = [Option<FoldedSample>; 4];

/// Правило сложения ячейки — его реализуют кандидаты, решающие по ячейке.
pub trait CellRule {
    type Error: std::error::Error + 'static;

    /// Сложить ячейку (в том числе без истории у некоторых или всех отсчётов).
    fn fold_cell(&self, cell: &CellContext<'_>) -> Result<CellFold, Self::Error>;
}

/// Обработать кадр по решению учёта, складывая по ячейкам. Начало памяти — как у
/// [`crate::driver::run_frame`] (правило не зовётся).
pub fn run_frame_by_cells<R: CellRule>(
    decision: &FrameDecision,
    input: FrameInput<'_>,
    memory: Option<&TemporalMemory>,
    params: &TemporalParams,
    rule: &R,
) -> Result<FrameResult, DriverError<R::Error>> {
    match checked_decision(decision, input, memory)? {
        CheckedDecision::Restart => restart(input, params.saturation),
        CheckedDecision::Fold { plan, memory } => fold_by_cells(plan, input, memory, params, rule),
    }
}

fn fold_by_cells<R: CellRule>(
    plan: &FoldPlan,
    input: FrameInput<'_>,
    memory: &TemporalMemory,
    params: &TemporalParams,
    rule: &R,
) -> Result<FrameResult, DriverError<R::Error>> {
    let frame = FoldFrame::new(plan, input, memory, params);
    let geometry = frame.geometry();
    let mut written = FoldedPlanes::new(geometry);
    for cell_y in 0..geometry.height().div_ceil(2) {
        for cell_x in 0..geometry.width().div_ceil(2) {
            let (origin_x, origin_y) = (cell_x * 2, cell_y * 2);
            let samples = CellSlot::ALL.map(|slot| {
                let (dx, dy) = slot.offset();
                let (x, y) = (origin_x + dx, origin_y + dy);
                geometry
                    .contains(i64::from(x), i64::from(y))
                    .then(|| frame.sample_context(x, y))
            });
            let folded = rule
                .fold_cell(&CellContext { samples })
                .map_err(|error| DriverError::Rule {
                    x: origin_x,
                    y: origin_y,
                    error,
                })?;
            for (sample, result) in samples.iter().zip(folded) {
                match (sample, result) {
                    (Some(sample), Some(result)) => frame.write(sample.x, sample.y, result, &mut written)?,
                    (None, None) => {}
                    (_, result) => {
                        return Err(DriverError::RuleBrokeInvariant {
                            x: origin_x,
                            y: origin_y,
                            violation: RuleViolation::CellShapeMismatch,
                            value: result.map_or(f32::NAN, |folded| folded.value),
                            count: result.map_or(f32::NAN, |folded| folded.count),
                        });
                    }
                }
            }
        }
    }
    Ok(written.into_result(geometry))
}
