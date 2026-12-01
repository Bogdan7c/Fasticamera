//! Раскладка памяти временного слоя на GPU: точность значений, размеры плоскостей, кодировка карты накопления.
//! Шейдерная половина — `shaders/temporal_memory.glsl` (раскладка описана там же, держать в согласии).
//!
//! # Что лежит в памяти
//! * **Значения** — линейный сигнал сенсора при опорной экспозиции (`m = плоскость / (g·r)`, единицы
//!   `denoise-model`), по строкам: [`HistoryPrecision::F32`] — `f32` на отсчёт, [`HistoryPrecision::F16`] — `f16`,
//!   парами в 32-битных словах (округление к ближайшему чётному целочисленными операциями шейдера — не `packHalf2x16`, у которого округление не задано; младшая половина — чётный отсчёт).
//! * **Карта накопления** — `f16` на отсчёт парами в словах: `n ≥ 1` — эффективное число сложенных кадров,
//!   ЗНАК — метка насыщения (`−n`: значение памяти записано из насыщенного или обрезанного отсчёта), `0` — памяти
//!   нет. Метка рядом со счётом стоит ноль лишних байт: знак `n` свободен, потому что `n ≥ 1`.
//!   Точность `f16` для счёта: шаг 1/1024 у 1–2 кадров, 1/32 у 32–64 кадров — на вес нового кадра `1/n` это
//!   относительная ошибка ≤ 2⁻¹¹.
//! * Две пары «значения + карта» по кругу: кадр читает пару прошлого кадра выборкой по чужим ячейкам и пишет
//!   другую (на месте была бы гонка между группами).

use ash::vk;
use denoise_model::SensorSaturation;

/// Точность значений памяти (выбирается при создании; стенд насыщения меряет обе).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryPrecision {
    /// `f32` — как плоскость шва; 4 байта на отсчёт.
    F32,
    /// `f16` — 2 байта на отсчёт: относительная ошибка значения ≤ 2⁻¹¹ (≈ 0,05 %), что много ниже шума одного
    /// кадра. Перевод — целочисленный, с округлением к ближайшему чётному и честными денормалями
    /// (`temporal_f32_to_f16`): встроенный `packHalf2x16` на RADV округляет к нулю (сдвиг памяти вниз копился бы
    /// с каждым кадром), а Adreno сбрасывает денормали `f16`. Ниже `2⁻¹⁴` шаг — `2⁻²⁴` абсолютный.
    F16,
}

impl HistoryPrecision {
    /// Обе точности по порядку.
    pub const ALL: [Self; 2] = [Self::F32, Self::F16];

    /// Байт на отсчёт в плоскости значений.
    pub const fn value_bytes_per_sample(self) -> u64 {
        match self {
            Self::F32 => 4,
            Self::F16 => 2,
        }
    }
}

/// Байт на отсчёт карты накопления (`f16`).
pub const COUNT_BYTES_PER_SAMPLE: u64 = 2;
/// Сколько пар «значения + карта» держит слой (кадр читает одну, пишет другую).
pub const HISTORY_PAIRS: u64 = 2;

/// Размер плоскости непригоден для временного слоя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ExtentError {
    /// Нить шейдера — ячейка 2×2, пары `f16` — соседние по строке отсчёты: обе стороны чётные и не меньше 2.
    #[error("плоскость {width}×{height}: временному слою нужны чётные стороны не меньше 2")]
    NotWholeCells { width: u32, height: u32 },
}

/// Размеры плоскостей памяти для кадра `extent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLayout {
    extent: vk::Extent2D,
    precision: HistoryPrecision,
}

impl HistoryLayout {
    pub fn new(extent: vk::Extent2D, precision: HistoryPrecision) -> Result<Self, ExtentError> {
        let whole_cells = |side: u32| side >= 2 && side.is_multiple_of(2);
        if !(whole_cells(extent.width) && whole_cells(extent.height)) {
            return Err(ExtentError::NotWholeCells {
                width: extent.width,
                height: extent.height,
            });
        }
        Ok(Self { extent, precision })
    }

    pub const fn extent(&self) -> vk::Extent2D {
        self.extent
    }

    pub const fn precision(&self) -> HistoryPrecision {
        self.precision
    }

    /// Отсчётов в плоскости.
    pub fn samples(&self) -> u64 {
        u64::from(self.extent.width) * u64::from(self.extent.height)
    }

    /// Байт плоскости значений.
    pub fn value_plane_bytes(&self) -> u64 {
        self.samples() * self.precision.value_bytes_per_sample()
    }

    /// Байт карты накопления.
    pub fn count_plane_bytes(&self) -> u64 {
        self.samples() * COUNT_BYTES_PER_SAMPLE
    }

    /// Байт всей памяти слоя (две пары).
    pub fn history_bytes(&self) -> u64 {
        HISTORY_PAIRS * (self.value_plane_bytes() + self.count_plane_bytes())
    }

    /// Байт плоскости кадра шва (`f32` на отсчёт), которую слой читает и пишет.
    pub fn frame_plane_bytes(&self) -> u64 {
        self.samples() * 4
    }

    /// Ячеек 2×2 по осям (сетка dispatch).
    pub fn cells(&self) -> (u32, u32) {
        (self.extent.width / 2, self.extent.height / 2)
    }
}

/// Отсчёт карты накопления, раскодированный на CPU (тесты, диагностика стенда).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountSample {
    /// Сколько кадров сложилось (`0` — памяти нет).
    pub frames: f32,
    /// Метка насыщения значения памяти.
    pub saturation: SensorSaturation,
}

impl CountSample {
    /// Раскодировать 16 бит `f16` карты (см. модуль).
    pub fn from_bits(bits: u16) -> Self {
        let signed = f16_bits_to_f32(bits);
        Self {
            frames: signed.abs(),
            saturation: if signed < 0.0 {
                SensorSaturation::Saturated
            } else {
                SensorSaturation::Unsaturated
            },
        }
    }
}

/// Раскодировать плоскость памяти из байт буфера (`little-endian`, как пишет GPU) в `f32` по отсчётам.
pub fn decode_values(bytes: &[u8], precision: HistoryPrecision) -> Vec<f32> {
    match precision {
        HistoryPrecision::F32 => bytes
            .chunks_exact(4)
            .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .collect(),
        HistoryPrecision::F16 => bytes
            .chunks_exact(2)
            .map(|half| f16_bits_to_f32(u16::from_le_bytes([half[0], half[1]])))
            .collect(),
    }
}

/// Раскодировать карту накопления из байт буфера.
pub fn decode_counts(bytes: &[u8]) -> Vec<CountSample> {
    bytes
        .chunks_exact(2)
        .map(|half| CountSample::from_bits(u16::from_le_bytes([half[0], half[1]])))
        .collect()
}

/// `f16` (IEEE 754 binary16) → `f32` точно: каждое `f16` представимо в `f32`.
pub fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((bits >> 10) & 0x1f);
    let mantissa = f32::from(bits & 0x03ff);
    // Степени двойки и мантисса до 1023 — точные f32, произведение тоже точное.
    let magnitude = match exponent {
        0 => mantissa * 2f32.powi(-24),
        31 if mantissa == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1024.0 + mantissa) * 2f32.powi(exponent - 25),
    };
    sign * magnitude
}

/// `f32` → ближайшее `f16` (округление к чётному), как `packHalf2x16` у GPU с округлением RTE. Нужен эталону,
/// чтобы перевести память CPU в точность памяти GPU.
pub fn round_to_f16(value: f32) -> f32 {
    if !value.is_finite() || value == 0.0 {
        return value;
    }
    let magnitude = value.abs();
    // Шаг сетки f16 у этого значения: 2^(e − 10) для нормальных, 2^−24 для денормалей.
    let exponent = magnitude.log2().floor().max(-14.0) as i32;
    let step = 2f32.powi(exponent - 10);
    let rounded = (magnitude / step).round_ties_even() * step;
    // 65504 — наибольшее конечное f16; дальше — бесконечность.
    let rounded = if rounded > 65504.0 { f32::INFINITY } else { rounded };
    rounded.copysign(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_bytes_match_the_documented_per_sample_costs() {
        let extent = vk::Extent2D {
            width: 4096,
            height: 3072,
        };
        let f32_layout = HistoryLayout::new(extent, HistoryPrecision::F32).unwrap();
        let f16_layout = HistoryLayout::new(extent, HistoryPrecision::F16).unwrap();
        // 12 582 912 отсчётов: две пары по (4 + 2) и (2 + 2) байта.
        assert_eq!(f32_layout.history_bytes(), 150_994_944);
        assert_eq!(f16_layout.history_bytes(), 100_663_296);
        assert_eq!(f32_layout.cells(), (2048, 1536));
    }

    #[test]
    fn odd_or_degenerate_extents_are_refused() {
        for (width, height) in [(5, 4), (4, 3), (0, 4)] {
            assert!(HistoryLayout::new(vk::Extent2D { width, height }, HistoryPrecision::F16).is_err());
        }
    }

    #[test]
    fn half_decoding_and_rounding_agree_on_known_values() {
        assert_eq!(f16_bits_to_f32(0x3c00), 1.0);
        assert_eq!(f16_bits_to_f32(0xc000), -2.0);
        assert_eq!(f16_bits_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(f16_bits_to_f32(0x7bff), 65504.0);
        assert_eq!(round_to_f16(1.0 + 2f32.powi(-11)), 1.0, "половина шага — к чётному");
        assert_eq!(round_to_f16(1.0 + 3.0 * 2f32.powi(-11)), 1.0 + 2f32.powi(-9));
        assert_eq!(round_to_f16(-0.1), -f16_bits_to_f32(0x2e66));
        let saturated = CountSample::from_bits(0xc400); // −4
        assert_eq!(
            (saturated.frames, saturated.saturation),
            (4.0, SensorSaturation::Saturated)
        );
        assert_eq!(CountSample::from_bits(0).frames, 0.0);
    }
}
