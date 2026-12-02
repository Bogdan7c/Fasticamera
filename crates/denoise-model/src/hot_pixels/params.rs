//! Параметры и ручки стадии коррекции горячих и холодных пикселей.

use crate::candidates::knob::KnobRange;

/// Какая ручка стадии горячих пикселей.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotPixelKnob {
    HotSigma,
    ColdSigma,
    PointProtectSigma,
}

/// Значение ручки вне её диапазона или нечисловое.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("ручка {knob:?} = {value} вне диапазона {range:?}")]
pub struct InvalidHotPixelKnob {
    pub knob: HotPixelKnob,
    pub value: f32,
    pub range: KnobRange,
}

fn checked(knob: HotPixelKnob, range: KnobRange, value: f32) -> Result<f32, InvalidHotPixelKnob> {
    if range.admits(value) {
        Ok(value)
    } else {
        Err(InvalidHotPixelKnob { knob, value, range })
    }
}

/// Порог горячего пикселя в сигмах модели шума над максимумом 8 соседей своего цвета.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HotSigma(f32);

impl HotSigma {
    pub const RANGE: KnobRange = KnobRange {
        min: 3.0,
        max: 12.0,
        default: 6.0,
    };

    pub fn new(sigmas: f32) -> Result<Self, InvalidHotPixelKnob> {
        checked(HotPixelKnob::HotSigma, Self::RANGE, sigmas).map(Self)
    }

    pub const fn sigmas(self) -> f32 {
        self.0
    }
}

impl Default for HotSigma {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Порог холодного (тёмного) пикселя в сигмах модели шума ниже минимума 8 соседей своего цвета.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColdSigma(f32);

impl ColdSigma {
    pub const RANGE: KnobRange = KnobRange {
        min: 3.0,
        max: 12.0,
        default: 7.0,
    };

    pub fn new(sigmas: f32) -> Result<Self, InvalidHotPixelKnob> {
        checked(HotPixelKnob::ColdSigma, Self::RANGE, sigmas).map(Self)
    }

    pub const fn sigmas(self) -> f32 {
        self.0
    }
}

impl Default for ColdSigma {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Порог защиты настоящей яркой точки: какое отклонение ближайших соседей других цветов в окне
/// 5×5 (в сигмах их собственной модели шума) доказывает, что точка протяжённая (2–3+ пикселя),
/// а не одиночный дефект сенсора.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointProtectSigma(f32);

impl PointProtectSigma {
    pub const RANGE: KnobRange = KnobRange {
        min: 1.5,
        max: 8.0,
        default: 3.5,
    };

    pub fn new(sigmas: f32) -> Result<Self, InvalidHotPixelKnob> {
        checked(HotPixelKnob::PointProtectSigma, Self::RANGE, sigmas).map(Self)
    }

    pub const fn sigmas(self) -> f32 {
        self.0
    }
}

impl Default for PointProtectSigma {
    fn default() -> Self {
        Self(Self::RANGE.default)
    }
}

/// Все ручки коррекции горячих/холодных пикселей.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HotPixelParams {
    pub hot_sigma: HotSigma,
    pub cold_sigma: ColdSigma,
    pub point_protect_sigma: PointProtectSigma,
}
