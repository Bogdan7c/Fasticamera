//! Кандидат 2: рекурсивное накопление с зажимом памяти к окрестности текущего кадра (семейство TAA / SVGF: «variance
//! clipping», Salvi 2016; Schied 2017). CPU-правило — источник истины; шейдер `denoise-vulkan` повторяет его строка в
//! строку (`shaders/temporal_neighbourhood_clamp.glsl`).
//!
//! # Правило отсчёта (решает каждый отсчёт сам, по своему цвету)
//! 1. **Доверие.** Как у кандидата 1: история есть, ни текущее значение, ни история не обрезаны и не насыщены. Иначе —
//!    текущее значение, число кадров 1 (рамка пометит насыщение по своим правилам).
//! 2. **Окрестность.** Соседи 3×3 СВОЕГО цвета текущего кадра (шаг 2 пикселя; у края кадра — только те, что внутри:
//!    от 4 в углу до 9; соседей за краем не выдумываем повтором — повтор удвоил бы вес крайнего отсчёта в среднем и
//!    занизил бы разброс). Их среднее `μ` и разброс `σ_окр² = Σ(vᵢ − μ)² / (k − 1)` (несмещённая оценка дисперсии
//!    по `k` соседям; двухпроходная формула, без `Σv² − μ²`, которая теряет точность в `f32` шейдера).
//! 3. **Опорный разброс** `σ = √max(σ_окр², σ_шум²(μ))`, где `σ_шум²(μ)` — дисперсия одного кадра по модели шума
//!    ТЕКУЩЕГО кадра при значении `μ` (канал и усиление — самого отсчёта). Пол по модели шума нужен потому, что на
//!    ровном шумном месте разброс девяти соседей случайно бывает много меньше настоящего шума: коробка схлопнулась бы
//!    и резала честную память (пороги — от модели шума, инвариант 4).
//! 4. **Коробка** `[μ − γ'·σ, μ + γ'·σ]`, `γ'` — ширина коробки в сигмах (ручка [`BoxWidth`]), в тенях домноженная
//!    на `m + (1 − m)·min(сигнал / уровень, 1)`: `m` — ручка [`ShadowBoxWidth`], сигнал — `μ / g` (линейная доля
//!    белого при текущей экспозиции), уровень — ручка [`ClampShadowLevel`]. Линейный переход, а не ступень (как у
//!    кандидата 1: ступень дала бы контур и расходилась бы CPU ↔ GPU в последнем разряде).
//! 5. **Зажим.** История `h` (уже в единицах текущего кадра) зажимается в коробку: `h' = min(max(h, низ), верх)`.
//! 6. **Сброс счёта.** Насколько зажим сдвинул память: `d = |h − h'| / σ` (в сигмах опорного разброса). Надёжность
//!    `ρ = 1` при `d ≤ t`, `0` при `d ≥ 2t`, между ними — та же гладкая ступенька, что у кандидата 1 (по `d²`):
//!    `t` — ручка [`CountDropThreshold`]. Так отвергнутая память не сохраняет своё число кадров: иначе на открывшемся
//!    фоне зажатая память с весом `(n − 1)/n` тянула бы выход к краю коробки много кадров подряд. `σ = 0` (модель без
//!    шума чтения, `μ ≤ 0` и ровная окрестность): `d = 0`, если зажим ничего не сдвинул, иначе бесконечность.
//! 7. **Сложение**: `n' = min(ρ·n·сила + 1, предел)`, `w = (n' − 1)/n'`, `выход = v + (h' − v)·w`. При `ρ = 0` или
//!    силе 0 выход = `v` точно. Знак не трогается: коробка у чёрного уходит ниже нуля, и память туда тоже (инвариант 1).
//!
//! Соседи, обрезанные или насыщенные, входят в окрестность как есть (их значения — числа плоскости): проверять
//! обрезку каждого соседа стоило бы шейдеру уровня обрезки по карте в девяти точках на отсчёт.
//!
//! # Чем отличается от кандидата 1
//! Кандидат 1 спрашивает «объяснимо ли отличие кадра от памяти шумом» по всей ячейке 2×2. Этот — «лежит ли память в
//! разбросе соседей текущего кадра», по каждому отсчёту. Известная слабость семейства: у края движущегося предмета
//! окрестность сама содержит и предмет, и фон, коробка широка, и память предмета проходит — след шириной в шаг
//! окрестности (≈ 2 пикселя) на кадр. Её меряют тесты и стенд, а не прячут.

use noise_model::InvalidSignal;

use super::knob::KnobRange;
use super::noise_check::{current_only, reliability, trusted_history};
use crate::rule::{FoldedSample, SampleContext, TemporalRule};

/// Какая ручка кандидата 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClampKnob {
    Strength,
    BoxWidth,
    CountDropThreshold,
    ShadowBoxWidth,
    ShadowLevel,
}

/// Значение ручки кандидата 2 вне её диапазона (или нечисловое).
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("ручка {knob:?} = {value} вне диапазона {range:?}")]
pub struct InvalidClampKnob {
    pub knob: ClampKnob,
    pub value: f32,
    pub range: KnobRange,
}

/// Проверить значение ручки по её диапазону.
fn checked(knob: ClampKnob, range: KnobRange, value: f32) -> Result<f32, InvalidClampKnob> {
    if range.admits(value) {
        Ok(value)
    } else {
        Err(InvalidClampKnob { knob, value, range })
    }
}

/// Сила накопления `0…1`: множитель веса памяти. 0 — слой отдаёт текущий кадр, 1 — полное накопление до предела.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClampStrength(f32);

impl ClampStrength {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.0,
        max: 1.0,
        default: 1.0,
    };

    pub fn new(value: f32) -> Result<Self, InvalidClampKnob> {
        checked(ClampKnob::Strength, Self::RANGE, value).map(Self)
    }

    pub const fn value(self) -> f32 {
        self.0
    }
}

/// Ширина коробки — полуширина в сигмах опорного разброса окрестности (шаг 4 модуль-дока). УЖЕ — СТРОЖЕ: память
/// чаще зажимается (меньше следов, но и фактура мягче, и шума остаётся больше). Умолчание 1,25σ — середина
/// принятого в TAA «variance clipping» (1…1,5): среднее девяти соседей само шумит на σ/3, поэтому коробка уже 1σ
/// начинает резать честную память на ровном месте.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxWidth(f32);

impl BoxWidth {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.5,
        max: 4.0,
        default: 1.25,
    };

    pub fn new(sigmas: f32) -> Result<Self, InvalidClampKnob> {
        checked(ClampKnob::BoxWidth, Self::RANGE, sigmas).map(Self)
    }

    pub const fn sigmas(self) -> f32 {
        self.0
    }
}

/// Порог сброса счёта: на сколько сигм зажим может сдвинуть память, оставляя её число кадров целиком (вдвое больше —
/// счёт сброшен до одного кадра; шаг 6 модуль-дока). МЕНЬШЕ — память, вылетевшую из коробки, забывают быстрее.
/// Умолчание 1σ: зажим на долю сигмы — обычная поправка шума, на две и больше — память не та.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountDropThreshold(f32);

impl CountDropThreshold {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.1,
        max: 4.0,
        default: 1.0,
    };

    pub fn new(sigmas: f32) -> Result<Self, InvalidClampKnob> {
        checked(ClampKnob::CountDropThreshold, Self::RANGE, sigmas).map(Self)
    }

    pub const fn sigmas(self) -> f32 {
        self.0
    }
}

/// Множитель ширины коробки в тенях (у чёрного; к уровню [`ClampShadowLevel`] линейно переходит в 1). Меньше 1 —
/// строже в тенях (против пятнистой очистки), больше 1 — мягче (тени чище, риск следов). Умолчание 1 — тени как всё.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowBoxWidth(f32);

impl ShadowBoxWidth {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.25,
        max: 4.0,
        default: 1.0,
    };

    pub fn new(multiplier: f32) -> Result<Self, InvalidClampKnob> {
        checked(ClampKnob::ShadowBoxWidth, Self::RANGE, multiplier).map(Self)
    }

    pub const fn multiplier(self) -> f32 {
        self.0
    }
}

/// Где кончаются тени: линейный сигнал в долях белого при текущей экспозиции. Умолчание 2 % белого (как у
/// кандидата 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClampShadowLevel(f32);

impl ClampShadowLevel {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.001,
        max: 0.25,
        default: 0.02,
    };

    pub fn new(fraction_of_white: f32) -> Result<Self, InvalidClampKnob> {
        checked(ClampKnob::ShadowLevel, Self::RANGE, fraction_of_white).map(Self)
    }

    pub const fn fraction_of_white(self) -> f32 {
        self.0
    }
}

/// Ручки кандидата 2 (множители к модели шума и числу кадров, инвариант 4). Предел накопления — общий параметр
/// рамки (`TemporalParams::limit`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClampParams {
    pub strength: ClampStrength,
    pub box_width: BoxWidth,
    pub count_drop: CountDropThreshold,
    pub shadow_box_width: ShadowBoxWidth,
    pub shadow_level: ClampShadowLevel,
}

impl Default for ClampParams {
    fn default() -> Self {
        Self {
            strength: ClampStrength(ClampStrength::RANGE.default),
            box_width: BoxWidth(BoxWidth::RANGE.default),
            count_drop: CountDropThreshold(CountDropThreshold::RANGE.default),
            shadow_box_width: ShadowBoxWidth(ShadowBoxWidth::RANGE.default),
            shadow_level: ClampShadowLevel(ClampShadowLevel::RANGE.default),
        }
    }
}

/// Коробка окрестности отсчёта (шаги 2–4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NeighbourhoodBox {
    /// Среднее соседей своего цвета `μ`.
    pub mean: f64,
    /// Опорный разброс `σ = √max(σ_окр², σ_шум²(μ))`.
    pub sigma: f64,
    /// Нижняя и верхняя граница коробки.
    pub low: f64,
    pub high: f64,
}

/// Правило кандидата 2 для рамки по отсчётам.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NeighbourhoodClampRule {
    params: ClampParams,
}

impl NeighbourhoodClampRule {
    pub const fn new(params: ClampParams) -> Self {
        Self { params }
    }

    /// Коробка окрестности отсчёта `sample`.
    pub fn neighbourhood_box(&self, sample: &SampleContext<'_>) -> Result<NeighbourhoodBox, InvalidSignal> {
        let (mean, local_variance) = mean_and_spread(sample);
        // Значение μ конечно (среднее конечных), поэтому ошибка модели шума здесь — только у нечислового входа.
        let noise_variance = sample.noise_variance_at(mean as f32)?.value();
        let sigma = local_variance.max(noise_variance).sqrt();
        let half_width = self.effective_box_width(mean / sample.gain.value()) * sigma;
        Ok(NeighbourhoodBox {
            mean,
            sigma,
            low: mean - half_width,
            high: mean + half_width,
        })
    }

    /// Ширина коробки `γ'` в сигмах при линейном сигнале окрестности `signal` (шаг 4).
    fn effective_box_width(&self, signal: f64) -> f64 {
        let multiplier = f64::from(self.params.shadow_box_width.multiplier());
        let level = f64::from(self.params.shadow_level.fraction_of_white());
        let brightness = (signal / level).clamp(0.0, 1.0);
        f64::from(self.params.box_width.sigmas()) * (multiplier + (1.0 - multiplier) * brightness)
    }
}

/// Среднее и несмещённая дисперсия соседей своего цвета (шаг 2), двумя проходами. Сам отсчёт всегда среди соседей
/// (`k ≥ 1`); у плоскости 4×4 и больше в углу их 4. У крошечной плоскости 2×2 сосед один — разброс 0 (опорным
/// тогда остаётся шум по модели).
fn mean_and_spread(sample: &SampleContext<'_>) -> (f64, f64) {
    let mut sum = 0.0;
    let mut count = 0u32;
    for value in sample.neighbours.available() {
        sum += f64::from(value);
        count += 1;
    }
    // Сам отсчёт всегда среди соседей: count ≥ 1.
    let samples = f64::from(count.max(1));
    let mean = sum / samples;
    if count < 2 {
        return (mean, 0.0);
    }
    let squares: f64 = sample
        .neighbours
        .available()
        .map(|value| (f64::from(value) - mean).powi(2))
        .sum();
    (mean, squares / (samples - 1.0))
}

/// На сколько сигм зажим сдвинул память (шаг 6); `σ = 0` — 0 или бесконечность.
fn clamp_displacement(history: f64, clamped: f64, sigma: f64) -> f64 {
    let moved = (history - clamped).abs();
    if sigma > 0.0 {
        moved / sigma
    } else if moved == 0.0 {
        0.0
    } else {
        f64::INFINITY
    }
}

impl TemporalRule for NeighbourhoodClampRule {
    type Error = InvalidSignal;

    fn fold(&self, sample: &SampleContext<'_>) -> Result<FoldedSample, InvalidSignal> {
        let Some(history) = trusted_history(sample) else {
            return Ok(current_only(sample));
        };
        let neighbourhood = self.neighbourhood_box(sample)?;
        let history_value = f64::from(history.value);
        // max/min, а не f64::clamp: границы всегда упорядочены, но паника на краю не нужна никому.
        let clamped = history_value.max(neighbourhood.low).min(neighbourhood.high);
        let displacement = clamp_displacement(history_value, clamped, neighbourhood.sigma);
        let threshold = f64::from(self.params.count_drop.sigmas());
        let rho = reliability(displacement * displacement, threshold);
        let strength = f64::from(self.params.strength.value());
        let limit = f64::from(sample.limit.frames());
        let count = (rho * f64::from(history.count) * strength + 1.0).min(limit);
        let history_weight = (count - 1.0) / count;
        let current = f64::from(sample.current);
        Ok(FoldedSample {
            value: (current + (clamped - current) * history_weight) as f32,
            count: count as f32,
        })
    }
}

#[cfg(test)]
#[path = "neighbourhood_clamp_tests.rs"]
mod tests;
