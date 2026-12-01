//! Память прошлых кадров эталона: значения в линейных единицах сенсора при опорной экспозиции
//! (см. [`crate::exposure`]), карта «сколько кадров сложилось» и карта насыщения.
//!
//! # Карта насыщения
//! Отсчёт памяти, записанный из насыщенного (или обрезанного) значения, помечается насыщенным и
//! остаётся таким, пока его не перепишут. Без метки память обрезанного отсчёта, пересчитанная к
//! более короткой экспозиции (`m · r` при `r < 1`), упала бы ниже порога и выглядела бы честной,
//! хотя настоящий сигнал не известен. Метка — отдельная плоскость, а не особое значение счёта:
//! так смысл счёта («сколько кадров») не смешивается с доверием к значению. На GPU это может быть
//! один байт на отсчёт или бит рядом со счётом — решение GPU-crate-а.

use crate::clip::SensorSaturation;
use crate::plane::{CountPlane, MosaicPlane, PlaneGeometry};

/// Какие отсчёты памяти записаны из насыщенного значения.
#[derive(Debug, Clone, PartialEq)]
pub struct SaturationMap {
    geometry: PlaneGeometry,
    saturated: Vec<SensorSaturation>,
}

/// Число меток не совпадает с размером плоскости.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("в карте насыщения {expected} отсчётов, передано {actual}")]
pub struct SaturationLengthMismatch {
    pub expected: usize,
    pub actual: usize,
}

impl SaturationMap {
    /// Карта из меток по строкам.
    pub fn new(geometry: PlaneGeometry, saturated: Vec<SensorSaturation>) -> Result<Self, SaturationLengthMismatch> {
        let expected = geometry.sample_count();
        if saturated.len() != expected {
            return Err(SaturationLengthMismatch {
                expected,
                actual: saturated.len(),
            });
        }
        Ok(Self { geometry, saturated })
    }

    /// Метки, уже согласованные с геометрией рамкой сложения.
    pub(crate) fn from_checked(geometry: PlaneGeometry, saturated: Vec<SensorSaturation>) -> Self {
        Self { geometry, saturated }
    }

    /// Ни одного насыщенного отсчёта.
    pub fn unsaturated(geometry: PlaneGeometry) -> Self {
        Self {
            saturated: vec![SensorSaturation::Unsaturated; geometry.sample_count()],
            geometry,
        }
    }

    pub const fn geometry(&self) -> &PlaneGeometry {
        &self.geometry
    }

    /// Метка отсчёта `(x, y)`.
    pub fn saturation(&self, x: u32, y: u32) -> SensorSaturation {
        self.saturated[self.geometry.index(x, y)]
    }
}

/// Память прошлых кадров: три плоскости одной геометрии.
#[derive(Debug, Clone, PartialEq)]
pub struct TemporalMemory {
    linear_values: MosaicPlane,
    counts: CountPlane,
    saturation: SaturationMap,
}

/// Геометрии частей не совпадают.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("геометрия {part:?} не совпадает с геометрией текущего кадра")]
pub struct GeometryMismatch {
    pub part: FramePart,
}

/// Какая часть входа или памяти.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePart {
    Gains,
    /// Плоскость уровней обрезки текущего кадра.
    Clip,
    MemoryValues,
    MemoryCounts,
    MemorySaturation,
}

impl TemporalMemory {
    /// Память из частей (например, прочитанных с GPU для сверки); геометрии должны совпадать.
    pub fn new(
        linear_values: MosaicPlane,
        counts: CountPlane,
        saturation: SaturationMap,
    ) -> Result<Self, GeometryMismatch> {
        let geometry = linear_values.geometry();
        if counts.geometry() != geometry {
            return Err(GeometryMismatch {
                part: FramePart::MemoryCounts,
            });
        }
        if saturation.geometry() != geometry {
            return Err(GeometryMismatch {
                part: FramePart::MemorySaturation,
            });
        }
        Ok(Self {
            linear_values,
            counts,
            saturation,
        })
    }

    /// Части одной геометрии, собранные рамкой сложения.
    pub(crate) fn from_checked(linear_values: MosaicPlane, counts: CountPlane, saturation: SaturationMap) -> Self {
        Self {
            linear_values,
            counts,
            saturation,
        }
    }

    /// Значения памяти: линейный сигнал сенсора при опорной экспозиции (НЕ единицы плоскости).
    pub const fn linear_values(&self) -> &MosaicPlane {
        &self.linear_values
    }

    /// Карта «сколько кадров сложилось».
    pub const fn counts(&self) -> &CountPlane {
        &self.counts
    }

    /// Карта насыщения.
    pub const fn saturation(&self) -> &SaturationMap {
        &self.saturation
    }

    pub const fn geometry(&self) -> &PlaneGeometry {
        self.linear_values.geometry()
    }
}
