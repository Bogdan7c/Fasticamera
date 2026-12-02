//! Общие параметры и ручки пространственного слоя (DN7: раздельные яркостный и цветной шум,
//! тени, мелкая фактура и сила на свежих местах без накопления).
//!
//! Все ручки — множители к модели шума (инвариант 4), а не абсолютные пороги.

use crate::candidates::knob::KnobRange;

/// Какая ручка пространственного слоя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpatialKnob {
    LumaStrength,
    ChromaStrength,
    ShadowBoost,
    ShadowLevel,
    DetailPreserve,
    FreshBoost,
}

/// Значение ручки пространственного слоя вне диапазона или нечисловое.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("ручка {knob:?} = {value} вне диапазона {range:?}")]
pub struct InvalidSpatialKnob {
    pub knob: SpatialKnob,
    pub value: f32,
    pub range: KnobRange,
}

fn checked(knob: SpatialKnob, range: KnobRange, value: f32) -> Result<f32, InvalidSpatialKnob> {
    if range.admits(value) {
        Ok(value)
    } else {
        Err(InvalidSpatialKnob { knob, value, range })
    }
}

/// Сила чистки яркостного шума (`0…4`, 0 — яркость не трогается бит-в-бит).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaStrength(f32);

impl LumaStrength {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.0,
        max: 4.0,
        default: 1.0,
    };

    pub fn new(value: f32) -> Result<Self, InvalidSpatialKnob> {
        checked(SpatialKnob::LumaStrength, Self::RANGE, value).map(Self)
    }

    pub const fn value(self) -> f32 {
        self.0
    }
}

impl Default for LumaStrength {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Сила чистки цветного шума (`0…8`, 0 — цвет не трогается).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromaStrength(f32);

impl ChromaStrength {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.0,
        max: 8.0,
        default: 2.5,
    };

    pub fn new(value: f32) -> Result<Self, InvalidSpatialKnob> {
        checked(SpatialKnob::ChromaStrength, Self::RANGE, value).map(Self)
    }

    pub const fn value(self) -> f32 {
        self.0
    }
}

impl Default for ChromaStrength {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Усиление чистки в глубоких тенях (`0.25…4`, 1 — тени как всё).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowBoost(f32);

impl ShadowBoost {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.25,
        max: 4.0,
        default: 1.5,
    };

    pub fn new(value: f32) -> Result<Self, InvalidSpatialKnob> {
        checked(SpatialKnob::ShadowBoost, Self::RANGE, value).map(Self)
    }

    pub const fn multiplier(self) -> f32 {
        self.0
    }
}

impl Default for ShadowBoost {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Доля белого сенсора, выше которой теневое усиление плавно переходит в 1 (`0.001…0.25`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialShadowLevel(f32);

impl SpatialShadowLevel {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.001,
        max: 0.25,
        default: 0.03,
    };

    pub fn new(value: f32) -> Result<Self, InvalidSpatialKnob> {
        checked(SpatialKnob::ShadowLevel, Self::RANGE, value).map(Self)
    }

    pub const fn fraction_of_white(self) -> f32 {
        self.0
    }
}

impl Default for SpatialShadowLevel {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Сохранение мелкой фактуры (`0.25…4`: больше — строже краестоп, меньше размытия).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetailPreserve(f32);

impl DetailPreserve {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.25,
        max: 4.0,
        default: 1.0,
    };

    pub fn new(value: f32) -> Result<Self, InvalidSpatialKnob> {
        checked(SpatialKnob::DetailPreserve, Self::RANGE, value).map(Self)
    }

    pub const fn value(self) -> f32 {
        self.0
    }
}

impl Default for DetailPreserve {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Дополнительная сила чистки на свежих местах без накопления (`count = 1`, `0.5…4`).
/// На хорошо накопленных участках (`N >> 1`) плавно сходит к 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FreshBoost(f32);

impl FreshBoost {
    pub const RANGE: KnobRange = KnobRange {
        min: 0.5,
        max: 4.0,
        default: 1.5,
    };

    pub fn new(value: f32) -> Result<Self, InvalidSpatialKnob> {
        checked(SpatialKnob::FreshBoost, Self::RANGE, value).map(Self)
    }

    pub const fn value(self) -> f32 {
        self.0
    }
}

impl Default for FreshBoost {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Набор ручек пространственного слоя (единый для всех трёх кандидатов на стенде и в продукте).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpatialParams {
    pub luma_strength: LumaStrength,
    pub chroma_strength: ChromaStrength,
    pub shadow_boost: ShadowBoost,
    pub shadow_level: SpatialShadowLevel,
    pub detail_preserve: DetailPreserve,
    pub fresh_boost: FreshBoost,
}

impl SpatialParams {
    /// Нулевые силы яркости и цвета: стадия должна пропускать кадр бит-в-бит.
    pub fn is_zero_strength(&self) -> bool {
        self.luma_strength.value() == 0.0 && self.chroma_strength.value() == 0.0
    }
}

/// Эффективное число кадров по карте накопления: `0` («памяти нет») → `1.0` (шум одного кадра).
#[inline]
pub fn effective_count(raw_frames: f32) -> f32 {
    raw_frames.max(1.0)
}

/// Надбавка силы для свежих мест (`1 + (fresh_boost − 1) / n_eff`): при `N = 1` равна `fresh_boost`,
/// при большом `N` стремится к `1`.
#[inline]
pub fn fresh_multiplier(n_eff: f32, fresh_boost: f32) -> f32 {
    1.0 + (fresh_boost - 1.0) / n_eff
}

/// Теневой множитель по модулю линейного сигнала `|Y|` (чётная симметрия около чёрного исключает сдвиг среднего!).
#[inline]
pub fn shadow_multiplier(abs_linear_y: f32, shadow_boost: f32, shadow_level: f32) -> f32 {
    let t = (abs_linear_y / shadow_level).clamp(0.0, 1.0);
    shadow_boost + (1.0 - shadow_boost) * t
}

/// Итоговый масштаб шума от карты накопления: `fresh_multiplier(n_eff, fresh_boost) / sqrt(n_eff)`.
#[inline]
pub fn count_noise_scale(n_eff: f32, fresh_boost: f32) -> f32 {
    fresh_multiplier(n_eff, fresh_boost) / n_eff.sqrt()
}
