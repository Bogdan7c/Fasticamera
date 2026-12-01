//! Кандидат 1: рекурсивное накопление с проверкой отличия по модели шума (семейство Wronski 2019 /
//! Ehmann 2018). CPU-правило — источник истины; шейдер `denoise-vulkan` повторяет его строка в строку
//! (`shaders/temporal_noise_check.glsl`).
//!
//! # Правило ячейки 2×2
//! Решение «память здесь верна или нет» принимается по всей ячейке (четыре цвета вместе): так
//! статистика честнее (4 степени свободы вместо 1), а цвета ячейки не расходятся в решении.
//!
//! 1. **Вкладчики.** Отсчёт ячейки участвует в проверке, если у него есть история и ни текущее
//!    значение, ни история не обрезаны и не насыщены. Остальные отсчёты ячейки берут текущее значение,
//!    число кадров 1 (рамка пометит насыщение по своим правилам).
//! 2. **Отличие в сигмах.** Для вкладчика `c`:
//!    `d²_c = (v_c − h_c)² / (σ²(h_c) · (1 + 1/n_c))`, где `σ²(y)` — дисперсия одного кадра по модели
//!    шума ТЕКУЩЕГО кадра при значении `y` (`g·S·max(y,0) + g²·O`). Оценка сигнала для дисперсии — история
//!    `h_c`, а не текущее `v_c`: история усреднена и потому точнее; у дисперсии текущего кадра и истории
//!    одна оценка сигнала. `σ²(h)/n` — шум истории (ограничение: «как будто все кадры памяти сняты с
//!    текущим ISO», см. `SampleContext::history_noise_variance`). Нулевая дисперсия (модель без шума
//!    чтения и сигнал ≤ 0): отличие 0 даёт `d² = 0`, любое другое — бесконечность (память не верна).
//! 3. **Средний квадрат** `D = Σ d²_c / k`, `k` — число вкладчиков (1…4). При чистом шуме `E[D] = 1`.
//! 4. **Строгость в тенях.** Порог `s` (ручка [`Strictness`], в сигмах) домножается на
//!    `m + (1 − m) · min(сигнал / уровень, 1)`: `m` — ручка [`ShadowStrictness`], сигнал — среднее
//!    `h_c / g_c` вкладчиков (линейная доля белого при текущей экспозиции), уровень — ручка
//!    [`ShadowLevel`]. Линейный переход вместо ступени: ступень дала бы видимый контур и решала бы
//!    по-разному на CPU и GPU из-за последнего разряда.
//! 5. **Надёжность** `ρ`: 1 при `D ≤ s²`, 0 при `D ≥ (2s)²`, между ними — гладкая ступенька
//!    `1 − t²(3 − 2t)`, `t = (D − s²) / (3s²)` (умножениями, без встроенной `smoothstep`).
//! 6. **Сложение вкладчика**: `n' = min(ρ · n · сила + 1, предел)`, `w = (n' − 1) / n'`,
//!    `выход = v + (h − v) · w`. При `ρ = 0` или силе 0 `n' = 1`, `w = 0` и выход = `v` точно (память
//!    здесь отброшена). Сила 1 и `ρ = 1` — честное среднее `(n·h + v)/(n + 1)`.
//!
//! Предел накопления — общий параметр рамки (`TemporalParams::limit`), а не ручка кандидата: он один у
//! всех кандидатов.

use noise_model::InvalidSignal;

use crate::cell_driver::{CellContext, CellFold, CellRule};
use crate::clip::{SampleClip, SensorSaturation};
use crate::rule::{FoldedSample, SampleContext, WarpedHistory};

pub use super::knob::KnobRange;

/// Какая ручка кандидата.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoiseCheckKnob {
    Strength,
    Strictness,
    ShadowStrictness,
    ShadowLevel,
}

/// Значение ручки вне её диапазона (или нечисловое).
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("ручка {knob:?} = {value} вне диапазона {range:?}")]
pub struct InvalidNoiseCheckKnob {
    pub knob: NoiseCheckKnob,
    pub value: f32,
    pub range: KnobRange,
}

/// Проверить значение ручки по её диапазону.
fn checked(knob: NoiseCheckKnob, range: KnobRange, value: f32) -> Result<f32, InvalidNoiseCheckKnob> {
    if range.admits(value) {
        Ok(value)
    } else {
        Err(InvalidNoiseCheckKnob { knob, value, range })
    }
}

/// Сила накопления `0…1`: множитель веса памяти. 0 — слой отдаёт текущий кадр (память не копится),
/// 1 — полное накопление до предела.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FoldStrength(f32);

impl FoldStrength {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.0,
        max: 1.0,
        default: 1.0,
    };

    pub fn new(value: f32) -> Result<Self, InvalidNoiseCheckKnob> {
        checked(NoiseCheckKnob::Strength, Self::RANGE, value).map(Self)
    }

    pub const fn value(self) -> f32 {
        self.0
    }
}

/// Строгость проверки «это шум или движение», в сигмах модели шума: среднеквадратичное отличие кадра
/// от памяти, до которого память считается верной полностью (вдвое больше — не верна совсем).
/// МЕНЬШЕ — СТРОЖЕ: память чаще отбрасывается (меньше призраков, больше остаточного шума).
/// Умолчание 2σ: при чистом шуме по четырём отсчётам ячейки ложное отбрасывание начинается с
/// вероятностью ≈ 0,3 % (χ² с 4 степенями свободы выше 16).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Strictness(f32);

impl Strictness {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.5,
        max: 8.0,
        default: 2.0,
    };

    pub fn new(sigmas: f32) -> Result<Self, InvalidNoiseCheckKnob> {
        checked(NoiseCheckKnob::Strictness, Self::RANGE, sigmas).map(Self)
    }

    pub const fn sigmas(self) -> f32 {
        self.0
    }
}

/// Множитель строгости в тенях (у чёрного; к уровню [`ShadowLevel`] линейно переходит в 1).
/// Меньше 1 — строже в тенях (против пятнистой очистки), больше 1 — мягче. Умолчание 1 — тени как всё.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowStrictness(f32);

impl ShadowStrictness {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.25,
        max: 4.0,
        default: 1.0,
    };

    pub fn new(multiplier: f32) -> Result<Self, InvalidNoiseCheckKnob> {
        checked(NoiseCheckKnob::ShadowStrictness, Self::RANGE, multiplier).map(Self)
    }

    pub const fn multiplier(self) -> f32 {
        self.0
    }
}

/// Где кончаются тени: линейный сигнал в долях белого (при текущей экспозиции). Умолчание 2 % белого
/// (≈ −5,6 ступени от белого).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowLevel(f32);

impl ShadowLevel {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.001,
        max: 0.25,
        default: 0.02,
    };

    pub fn new(fraction_of_white: f32) -> Result<Self, InvalidNoiseCheckKnob> {
        checked(NoiseCheckKnob::ShadowLevel, Self::RANGE, fraction_of_white).map(Self)
    }

    pub const fn fraction_of_white(self) -> f32 {
        self.0
    }
}

/// Ручки кандидата 1 (значения — множители к модели шума и числу кадров, инвариант 4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseCheckParams {
    pub strength: FoldStrength,
    pub strictness: Strictness,
    pub shadow_strictness: ShadowStrictness,
    pub shadow_level: ShadowLevel,
}

impl Default for NoiseCheckParams {
    fn default() -> Self {
        Self {
            strength: FoldStrength(FoldStrength::RANGE.default),
            strictness: Strictness(Strictness::RANGE.default),
            shadow_strictness: ShadowStrictness(ShadowStrictness::RANGE.default),
            shadow_level: ShadowLevel(ShadowLevel::RANGE.default),
        }
    }
}

/// Правило кандидата 1 для рамки по ячейкам.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseCheckRule {
    params: NoiseCheckParams,
}

impl NoiseCheckRule {
    pub const fn new(params: NoiseCheckParams) -> Self {
        Self { params }
    }

    /// Строгость `s` для ячейки со средним линейным сигналом истории `signal` (шаг 4 модуль-дока).
    fn effective_strictness(&self, signal: f64) -> f64 {
        let multiplier = f64::from(self.params.shadow_strictness.multiplier());
        let level = f64::from(self.params.shadow_level.fraction_of_white());
        let brightness = (signal / level).clamp(0.0, 1.0);
        f64::from(self.params.strictness.sigmas()) * (multiplier + (1.0 - multiplier) * brightness)
    }
}

/// История, с которой отсчёт может участвовать в проверке (шаг 1), или `None`. Это же правило доверия берёт
/// кандидат 2: обрезанное или насыщенное с честным не складывается ни у кого.
pub(crate) fn trusted_history(sample: &SampleContext<'_>) -> Option<WarpedHistory> {
    let history = sample.history?;
    let honest = sample.current_clip == SampleClip::BelowClip
        && sample.current_saturation == SensorSaturation::Unsaturated
        && history.clip == SampleClip::BelowClip
        && history.saturation == SensorSaturation::Unsaturated;
    honest.then_some(history)
}

/// Квадрат отличия в сигмах (шаг 2).
fn squared_deviation(sample: &SampleContext<'_>, history: &WarpedHistory) -> Result<f64, InvalidSignal> {
    let single_frame = sample.noise_variance_at(history.value)?.value();
    let denominator = single_frame * (1.0 + 1.0 / f64::from(history.count));
    let difference = f64::from(sample.current) - f64::from(history.value);
    Ok(if denominator > 0.0 {
        difference * difference / denominator
    } else if difference == 0.0 {
        0.0
    } else {
        f64::INFINITY
    })
}

/// Надёжность памяти по среднему квадрату отличия `mean_square` и строгости `strictness` (шаг 5).
pub(crate) fn reliability(mean_square: f64, strictness: f64) -> f64 {
    let full = strictness * strictness;
    let none = 4.0 * full;
    if mean_square <= full {
        1.0
    } else if mean_square >= none {
        0.0
    } else {
        let t = (mean_square - full) / (none - full);
        1.0 - t * t * (3.0 - 2.0 * t)
    }
}

/// Текущее значение без памяти.
pub(crate) fn current_only(sample: &SampleContext<'_>) -> FoldedSample {
    FoldedSample {
        value: sample.current,
        count: 1.0,
    }
}

impl CellRule for NoiseCheckRule {
    type Error = InvalidSignal;

    fn fold_cell(&self, cell: &CellContext<'_>) -> Result<CellFold, InvalidSignal> {
        let trusted = cell
            .samples
            .map(|sample| sample.and_then(|sample| trusted_history(&sample)));
        let mut chi_square = 0.0;
        let mut linear_signal = 0.0;
        let mut contributors = 0u32;
        for (sample, history) in cell.samples.iter().zip(&trusted) {
            if let (Some(sample), Some(history)) = (sample, history) {
                chi_square += squared_deviation(sample, history)?;
                linear_signal += f64::from(history.value) / sample.gain.value();
                contributors += 1;
            }
        }
        let rho = if contributors == 0 {
            0.0
        } else {
            let count = f64::from(contributors);
            reliability(chi_square / count, self.effective_strictness(linear_signal / count))
        };
        let strength = f64::from(self.params.strength.value());
        let mut folded: CellFold = [None; 4];
        for ((slot, sample), history) in folded.iter_mut().zip(&cell.samples).zip(&trusted) {
            *slot = sample.map(|sample| match history {
                None => current_only(&sample),
                Some(history) => {
                    let limit = f64::from(sample.limit.frames());
                    let count = (rho * f64::from(history.count) * strength + 1.0).min(limit);
                    let history_weight = (count - 1.0) / count;
                    let current = f64::from(sample.current);
                    FoldedSample {
                        value: (current + (f64::from(history.value) - current) * history_weight) as f32,
                        count: count as f32,
                    }
                }
            });
        }
        Ok(folded)
    }
}

#[cfg(test)]
#[path = "noise_check_tests.rs"]
mod tests;
