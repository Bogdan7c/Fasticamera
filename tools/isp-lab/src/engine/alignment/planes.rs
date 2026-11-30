//! Плоскости вида «Совмещение»: текущий кадр и прошлый, перенесённый по ответу модуля движения, на сетке уровня 0
//! пирамиды яркости (пиксель сетки = квадрат 2×2 мозаики). Чистая математика на CPU, без GPU и окна.
//!
//! # Что в плоскостях
//! Все три плоскости нормированы на белое (1,0 — насыщенный квадрат 2×2), поэтому усиление вида «в разах от
//! белого» не зависит от того, в каких единицах пирамида.
//! * `current` — яркость текущего кадра.
//! * `previous_aligned` — прошлый кадр в точке `transform.map(p)` (билинейно): `p` — центр пикселя цели в пикселях
//!   буфера. Перенос — общий у модуля движения (`camera_motion::image_align::warp_reference_onto_target`), с тем
//!   же правилом края, что у самого совмещения: читать можно до центров крайних пикселей включительно. Где
//!   перенос уходит за край прошлого кадра, стоит яркость текущего кадра: разность там ровно ноль (серый), а в
//!   средние такие пиксели не входят.
//! * `previous_unaligned` — прошлый кадр как есть (перенос «ничего»).
//!
//! # Координаты
//! Пирамида модуля движения помнит, где её мозаика начинается в буфере (`LumaLevel::origin_in_buffer`), поэтому
//! перенос, ось камеры и плоскости живут в одних координатах буфера при любом начале полезной области.

use camera_motion::TargetToReference;
use camera_motion::image_align::{LumaLevel, warp_reference_onto_target};

use crate::engine::alignment_api::DifferenceMeans;

/// Белое уровня 0 в единицах пирамиды: квадрат 2×2 суммирует четыре отсчёта за вычетом их чёрного, поэтому белое —
/// четыре белых отсчёта за вычетом суммы чёрных.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaWhite(f32);

impl LumaWhite {
    /// Белое из уровней сенсора: `4·белый − сумма чёрных квадрата`. `None` — белое не больше чёрного.
    pub fn from_sensor_levels(white_level: u32, black_level_pattern: [u32; 4]) -> Option<Self> {
        let black_sum: u32 = black_level_pattern.iter().sum();
        let white_sum = white_level.checked_mul(4)?;
        let span = white_sum.checked_sub(black_sum).filter(|span| *span > 0)?;
        Some(Self(span as f32))
    }

    /// Белое в единицах пирамиды.
    pub fn value(self) -> f32 {
        self.0
    }
}

/// Плоскости не собрались.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PlanesError {
    /// Уровни текущего и прошлого кадра разного размера.
    #[error("уровни кадров разного размера: {current:?} и {previous:?}")]
    SizeMismatch {
        /// Размер текущего.
        current: (u32, u32),
        /// Размер прошлого.
        previous: (u32, u32),
    },
    /// Уровень пуст или его пиксели не сходятся с размером.
    #[error("уровень пирамиды пуст или повреждён")]
    EmptyLevel,
}

/// Три плоскости и средние разности (см. модуль).
#[derive(Debug, Clone, PartialEq)]
pub struct AlignmentPlanes {
    /// Ширина сетки уровня 0.
    pub width: u32,
    /// Высота сетки уровня 0.
    pub height: u32,
    /// Текущий кадр, доли белого.
    pub current: Vec<f32>,
    /// Прошлый кадр, перенесённый по ответу модуля, доли белого.
    pub previous_aligned: Vec<f32>,
    /// Прошлый кадр без переноса, доли белого.
    pub previous_unaligned: Vec<f32>,
    /// Средние |разности| по одним и тем же пикселям.
    pub means: DifferenceMeans,
}

/// Что нужно для сборки плоскостей.
#[derive(Debug, Clone, Copy)]
pub struct PlanesInput<'a> {
    /// Уровень 0 текущего кадра (цели).
    pub current: &'a LumaLevel,
    /// Уровень 0 прошлого кадра (опорного).
    pub previous: &'a LumaLevel,
    /// Ответ модуля: для точки цели — где она в опорном кадре.
    pub transform: &'a TargetToReference,
    /// Белое в единицах пирамиды.
    pub white: LumaWhite,
}

impl AlignmentPlanes {
    /// Собирает плоскости и средние разности.
    pub fn build(input: PlanesInput<'_>) -> Result<Self, PlanesError> {
        let (current, previous) = (input.current, input.previous);
        let current_size = (current.width, current.height);
        if current_size != (previous.width, previous.height) {
            return Err(PlanesError::SizeMismatch {
                current: current_size,
                previous: (previous.width, previous.height),
            });
        }
        let pixel_count = current.width as usize * current.height as usize;
        if pixel_count == 0 || current.pixels.len() != pixel_count || previous.pixels.len() != pixel_count {
            return Err(PlanesError::EmptyLevel);
        }
        let inverse_white = 1.0 / input.white.value();
        let normalize = |value: f32| value * inverse_white;
        let mut planes = Self {
            width: current.width,
            height: current.height,
            current: current.pixels.iter().copied().map(normalize).collect(),
            previous_aligned: Vec::with_capacity(pixel_count),
            previous_unaligned: previous.pixels.iter().copied().map(normalize).collect(),
            means: DifferenceMeans {
                aligned_percent: 0.0,
                unaligned_percent: 0.0,
                compared_pixels: 0,
            },
        };
        let warped = warp_reference_onto_target(previous, current, input.transform);
        let mut sums = DifferenceSums::default();
        for (index, sample) in warped.samples.iter().enumerate() {
            let current_value = planes.current[index];
            match sample.value().map(normalize) {
                Some(aligned) => {
                    sums.add(
                        f64::from((current_value - aligned).abs()),
                        f64::from((current_value - planes.previous_unaligned[index]).abs()),
                    );
                    planes.previous_aligned.push(aligned);
                }
                // Перенос ушёл за край прошлого кадра: сравнивать не с чем, разность нулевая.
                None => planes.previous_aligned.push(current_value),
            }
        }
        planes.means = sums.means();
        Ok(planes)
    }
}

/// Накопитель средних по общему набору пикселей.
#[derive(Debug, Default)]
struct DifferenceSums {
    aligned: f64,
    unaligned: f64,
    pixels: u64,
}

impl DifferenceSums {
    fn add(&mut self, aligned_abs: f64, unaligned_abs: f64) {
        self.aligned += aligned_abs;
        self.unaligned += unaligned_abs;
        self.pixels += 1;
    }

    /// Средние в процентах белого (ноль сравнённых пикселей — нули, а не NaN).
    fn means(&self) -> DifferenceMeans {
        let percent = |sum: f64| {
            if self.pixels == 0 {
                0.0
            } else {
                100.0 * sum / self.pixels as f64
            }
        };
        DifferenceMeans {
            aligned_percent: percent(self.aligned),
            unaligned_percent: percent(self.unaligned),
            compared_pixels: self.pixels,
        }
    }
}

#[cfg(test)]
#[path = "planes_tests.rs"]
mod planes_tests;
