//! Ошибки мер качества шумодава. Все исходы различимы: каждый вариант — отдельная причина,
//! ничего не сливается в общий «не получилось».

use thiserror::Error;

use crate::plane::CfaLayout;

/// Ошибка построения плоскости, эталона или измерителя.
#[derive(Debug, Error, PartialEq)]
pub enum MetricsError {
    /// Мозаика режется на квадраты 2×2, поэтому обе стороны должны быть чётными и ненулевыми.
    #[error("размеры мозаики {width}×{height} должны быть чётными и ненулевыми")]
    InvalidDimensions { width: usize, height: usize },

    /// Число отсчётов не равно ширине × высоте.
    #[error("для мозаики {width}×{height} ожидалось {expected} отсчётов, передано {actual}")]
    SampleCountMismatch {
        width: usize,
        height: usize,
        expected: usize,
        actual: usize,
    },

    /// В отсчётах есть NaN или бесконечность: меры над ними были бы тихо испорчены.
    #[error("отсчёт №{index} мозаики не является конечным числом")]
    NonFiniteSample { index: usize },

    /// Размер кадра не совпал с размером эталона/серии.
    #[error(
        "размер кадра {actual_width}×{actual_height} не совпадает с ожидаемым \
         {expected_width}×{expected_height}"
    )]
    DimensionsMismatch {
        expected_width: usize,
        expected_height: usize,
        actual_width: usize,
        actual_height: usize,
    },

    /// Раскладка CFA кадра не совпала с раскладкой эталона/серии.
    #[error("раскладка CFA кадра {actual:?} не совпадает с ожидаемой {expected:?}")]
    LayoutMismatch { expected: CfaLayout, actual: CfaLayout },

    /// Эталон просили построить, не добавив ни одного кадра.
    #[error("эталон пуст: не добавлено ни одного кадра")]
    EmptyReference,

    /// Один кадр даёт среднее, но не даёт оценки собственного шума эталона.
    #[error("для оценки шума эталона нужно не меньше двух кадров, добавлено {frames}")]
    TooFewReferenceFrames { frames: usize },

    /// Границы зон яркости должны строго возрастать и быть конечными.
    #[error("границы зон яркости должны быть конечными и строго возрастать: {thresholds}")]
    InvalidZoneThresholds { thresholds: String },

    /// Радиус окна размытия — число квадратов 2×2 вокруг точки; ноль означал бы «без размытия».
    #[error("радиус окна «{setting}» должен быть не меньше одного квадрата 2×2")]
    InvalidRadius { setting: &'static str },

    /// Порог ровности или минимальное среднее — не конечное или отрицательное число.
    #[error("настройка «{setting}» должна быть конечной и неотрицательной")]
    InvalidThreshold { setting: &'static str },

    /// Мерцание — разность соседних кадров; из одного кадра её не получить.
    #[error("для меры мерцания нужно не меньше двух кадров серии, подано {frames}")]
    TooFewFlickerFrames { frames: usize },
}
