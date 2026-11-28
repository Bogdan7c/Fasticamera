//! Числа с проверкой: качество кодера и поправка экспозиции памяти съёмки.

use serde::{Deserialize, Serialize};

/// Наименьшее допустимое качество кодера (шкала libjpeg/HEIF: 1..=100).
pub const MIN_ENCODER_QUALITY: u8 = 1;
/// Наибольшее допустимое качество кодера.
pub const MAX_ENCODER_QUALITY: u8 = 100;
/// Умолчание качества: `[estimate]` 95 — «почти без потерь», окончательно выбирает владелец
/// в 16x по фото и весу файла (решение 148, 353).
pub const DEFAULT_ENCODER_QUALITY: u8 = 95;

/// Качество сжатия снимка (HEIF или JPEG), 1..=100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct EncoderQuality(u8);

/// Качество вне 1..=100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("качество {value} вне допустимого диапазона {MIN_ENCODER_QUALITY}..={MAX_ENCODER_QUALITY}")]
pub struct EncoderQualityError {
    /// Что пришло.
    pub value: u8,
}

impl EncoderQuality {
    /// Умолчание (см. [`DEFAULT_ENCODER_QUALITY`]).
    pub const DEFAULT: Self = Self(DEFAULT_ENCODER_QUALITY);

    /// Число 1..=100 для кодера.
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl Default for EncoderQuality {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u8> for EncoderQuality {
    type Error = EncoderQualityError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if (MIN_ENCODER_QUALITY..=MAX_ENCODER_QUALITY).contains(&value) {
            Ok(Self(value))
        } else {
            Err(EncoderQualityError { value })
        }
    }
}

impl From<EncoderQuality> for u8 {
    fn from(quality: EncoderQuality) -> Self {
        quality.0
    }
}

/// Наибольшая по модулю запоминаемая поправка EV: совпадает с широким диапазоном
/// `EvRange::ThreeStops` (решение 346).
pub const MAX_EXPOSURE_BIAS_EV: f32 = 3.0;

/// Поправка экспозиции в стопах для памяти съёмки: конечное число, `|v| ≤ 3`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct ExposureBiasEv(f32);

/// Поправка не число, бесконечна или вне диапазона.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("поправка EV {value} должна быть конечным числом с модулем не больше {MAX_EXPOSURE_BIAS_EV}")]
pub struct ExposureBiasError {
    /// Что пришло.
    pub value: f32,
}

impl ExposureBiasEv {
    /// Без поправки.
    pub const ZERO: Self = Self(0.0);

    /// Значение в стопах.
    pub const fn value(self) -> f32 {
        self.0
    }
}

impl Default for ExposureBiasEv {
    fn default() -> Self {
        Self::ZERO
    }
}

impl TryFrom<f32> for ExposureBiasEv {
    type Error = ExposureBiasError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        // NaN не проходит `abs() <= max` (сравнение ложно), бесконечность — тоже.
        if value.is_finite() && value.abs() <= MAX_EXPOSURE_BIAS_EV {
            Ok(Self(value))
        } else {
            Err(ExposureBiasError { value })
        }
    }
}

impl From<ExposureBiasEv> for f32 {
    fn from(bias: ExposureBiasEv) -> Self {
        bias.0
    }
}
