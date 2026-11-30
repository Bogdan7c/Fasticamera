//! Уровни чёрного и белого серии: от них зависит нормировка сигнала `x = (DN − чёрный) / (белый − чёрный)`
//! (та же, что у профиля Camera2 и DNG `NoiseProfile`).

use noise_model::QuadPosition;
use serde::Serialize;

/// Откуда взяты уровни.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelsSource {
    /// Статические характеристики камеры (`BLACK_LEVEL_PATTERN`, `WHITE_LEVEL`).
    Static,
    /// Покадровые динамические уровни результата (среднее по кадрам серии): HAL сообщает их, когда чёрный
    /// сенсора дрейфует с температурой и усилением.
    Dynamic,
}

/// Уровни чёрного по позициям квадрата 2×2 и белый уровень серии.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ChannelLevels {
    /// Чёрный по позициям квадрата, DN.
    pub black: [f64; QuadPosition::COUNT],
    /// Белый уровень, DN.
    pub white: f64,
    /// Откуда уровни.
    pub source: LevelsSource,
}

impl ChannelLevels {
    /// Чёрный позиции, DN.
    pub fn black_of(&self, position: QuadPosition) -> f64 {
        self.black[position.index()]
    }

    /// Диапазон нормировки позиции `белый − чёрный`, DN.
    pub fn range_of(&self, position: QuadPosition) -> f64 {
        self.white - self.black_of(position)
    }

    /// Нормированный сигнал по отсчёту (или среднему) в DN.
    pub fn normalize(&self, position: QuadPosition, value_dn: f64) -> f64 {
        (value_dn - self.black_of(position)) / self.range_of(position)
    }

    /// Дисперсия в DN² → дисперсия в нормированных единицах.
    pub fn variance_to_normalized(&self, position: QuadPosition, variance_dn2: f64) -> f64 {
        let range = self.range_of(position);
        variance_dn2 / (range * range)
    }

    /// Дисперсия квантования целых DN (`1/12`, равномерная ошибка округления) в нормированных единицах.
    pub fn quantization_variance_normalized(&self, position: QuadPosition) -> f64 {
        self.variance_to_normalized(position, QUANTIZATION_VARIANCE_DN2)
    }
}

/// Дисперсия ошибки округления до целого DN: равномерное распределение шириной 1 даёт `1/12`.
pub const QUANTIZATION_VARIANCE_DN2: f64 = 1.0 / 12.0;
