//! Вход карты накопления и различимые исходы пространственного слоя.

use noise_model::NoModelReason;

/// Карта накопления, поданная пространственному слою на кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpatialCountInput<'a> {
    /// Временной слой в цепочке объявлен (или ожидается), но карты не отдал — различимый пропуск.
    Missing,
    /// Работа без временного слоя: везде считается `N = 1` (чистка одного кадра).
    SingleFrame,
    /// Однобайтовая карта накопления по ячейкам 2×2 (`ByteCount`, `W/2 × H/2`).
    CellByteCounts {
        counts: &'a [u8],
        cell_width: u32,
        cell_height: u32,
    },
}

/// Откуда взяты числа кадров при обработке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpatialCountKind {
    SingleFrame,
    AccumulationMap,
}

/// Почему пространственный слой пропустил кадр без изменений (выход = вход бит-в-бит).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpatialBypassReason {
    /// Нет модели шума кадра.
    NoNoiseModel(NoModelReason),
    /// Карта накопления отсутствовала (например, временной слой до неё не дал карту).
    NoCountMap,
    /// Обе ручки силы (яркость и цвет) равны нулю.
    ZeroStrength,
}

/// Исход кадра пространственного слоя.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpatialOutcome {
    Applied { count_source: SpatialCountKind },
    Bypassed(SpatialBypassReason),
}
