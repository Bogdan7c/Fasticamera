//! Плоскость мозаики (RAW до демозаика) и её разбор на квадраты 2×2.
//!
//! Отсчёты — линейные нормированные значения: 0 — чёрный, 1 — белый, бывают отрицательные
//! (шум вокруг нуля после вычитания чёрного). Тон, баланс белого и вид сюда не попадают.

use crate::error::MetricsError;

/// Раскладка цветового фильтра: какой цвет в каком углу квадрата 2×2
/// (порядок слева направо, сверху вниз).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CfaLayout {
    /// R G / G B
    Rggb,
    /// B G / G R
    Bggr,
    /// G R / B G
    Grbg,
    /// G B / R G
    Gbrg,
}

/// Цвет отсчёта мозаики.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CfaChannel {
    /// Красный.
    Red,
    /// Зелёный (в квадрате их два).
    Green,
    /// Синий.
    Blue,
}

/// Позиции цветов в квадрате: индекс `dy*2 + dx` (0 — левый верхний, 3 — правый нижний).
struct QuadSlots {
    red: usize,
    green_first: usize,
    green_second: usize,
    blue: usize,
}

impl CfaLayout {
    /// Единственный источник правды о раскладке: цвета по углам квадрата.
    const fn pattern(self) -> [CfaChannel; 4] {
        use CfaChannel::{Blue as B, Green as G, Red as R};
        match self {
            Self::Rggb => [R, G, G, B],
            Self::Bggr => [B, G, G, R],
            Self::Grbg => [G, R, B, G],
            Self::Gbrg => [G, B, R, G],
        }
    }

    /// Цвет отсчёта в позиции (`dx`, `dy`) внутри квадрата, оба — 0 или 1.
    pub fn channel_at(self, dx: usize, dy: usize) -> CfaChannel {
        self.pattern()[dy * 2 + dx]
    }

    /// Позиции цветов в квадрате: один проход по схеме, без поиска и без паник.
    fn slots(self) -> QuadSlots {
        let mut slots = QuadSlots {
            red: 0,
            green_first: 0,
            green_second: 0,
            blue: 0,
        };
        let mut greens_seen = 0;
        for (slot, channel) in self.pattern().into_iter().enumerate() {
            match channel {
                CfaChannel::Red => slots.red = slot,
                CfaChannel::Blue => slots.blue = slot,
                CfaChannel::Green if greens_seen == 0 => {
                    slots.green_first = slot;
                    greens_seen += 1;
                }
                CfaChannel::Green => slots.green_second = slot,
            }
        }
        slots
    }
}

/// Размер и раскладка плоскости: то, что должно совпасть у всех кадров серии и эталона.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneShape {
    /// Ширина мозаики в отсчётах.
    pub width: usize,
    /// Высота мозаики в отсчётах.
    pub height: usize,
    /// Раскладка CFA.
    pub layout: CfaLayout,
}

impl PlaneShape {
    /// Проверяет, что `actual` совпадает с этой формой; различает размер и раскладку.
    pub fn ensure_matches(self, actual: PlaneShape) -> Result<(), MetricsError> {
        if (self.width, self.height) != (actual.width, actual.height) {
            return Err(MetricsError::DimensionsMismatch {
                expected_width: self.width,
                expected_height: self.height,
                actual_width: actual.width,
                actual_height: actual.height,
            });
        }
        if self.layout != actual.layout {
            return Err(MetricsError::LayoutMismatch {
                expected: self.layout,
                actual: actual.layout,
            });
        }
        Ok(())
    }

    /// Число квадратов 2×2.
    pub fn quad_count(self) -> usize {
        (self.width / 2) * (self.height / 2)
    }
}

/// Мозаика одного кадра: линейные нормированные отсчёты `f32`.
#[derive(Clone, Debug, PartialEq)]
pub struct MosaicPlane {
    shape: PlaneShape,
    samples: Vec<f32>,
}

impl MosaicPlane {
    /// Создаёт плоскость, проверяя размеры, число отсчётов и их конечность.
    pub fn new(width: usize, height: usize, layout: CfaLayout, samples: Vec<f32>) -> Result<Self, MetricsError> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(MetricsError::InvalidDimensions { width, height });
        }
        let expected = width * height;
        if samples.len() != expected {
            return Err(MetricsError::SampleCountMismatch {
                width,
                height,
                expected,
                actual: samples.len(),
            });
        }
        if let Some(index) = samples.iter().position(|sample| !sample.is_finite()) {
            return Err(MetricsError::NonFiniteSample { index });
        }
        Ok(Self {
            shape: PlaneShape { width, height, layout },
            samples,
        })
    }

    /// Размер и раскладка.
    pub fn shape(&self) -> PlaneShape {
        self.shape
    }

    /// Отсчёты построчно.
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// Раскладывает мозаику на квадраты 2×2: яркость и два цветоразностных значения.
    pub fn to_quads(&self) -> QuadPlanes {
        let PlaneShape { width, height, layout } = self.shape;
        let slots = layout.slots();
        let (quad_width, quad_height) = (width / 2, height / 2);
        let mut quads = QuadPlanes::with_capacity(quad_width, quad_height);
        for quad_y in 0..quad_height {
            let top_row = &self.samples[(2 * quad_y) * width..(2 * quad_y + 1) * width];
            let bottom_row = &self.samples[(2 * quad_y + 1) * width..(2 * quad_y + 2) * width];
            for quad_x in 0..quad_width {
                let corners = [
                    top_row[2 * quad_x],
                    top_row[2 * quad_x + 1],
                    bottom_row[2 * quad_x],
                    bottom_row[2 * quad_x + 1],
                ];
                quads.push_quad(
                    corners[slots.red],
                    (corners[slots.green_first] + corners[slots.green_second]) * 0.5,
                    corners[slots.blue],
                );
            }
        }
        quads
    }
}

/// Три плоскости на квадрат 2×2 (размер — в квадратах, то есть вдвое меньше мозаики):
/// - яркость `(R + 2·G + B) / 4`, где G — среднее двух зелёных. Веса 1:2:1 повторяют долю
///   зелёных отсчётов в мозаике и не зависят от баланса белого и вида — это «сырая» яркость,
///   в которой считается яркостный шум;
/// - `R − G` и `B − G` — цветоразностные значения, в которых считается цветной шум.
///
/// Разделение нужно потому, что яркостным и цветным шумом владелец управляет разными ручками.
/// Тот же тип хранит и дисперсии (по тем же трём каналам) — смысл задаёт владелец значений.
#[derive(Clone, Debug, PartialEq)]
pub struct QuadPlanes {
    width: usize,
    height: usize,
    luma: Vec<f32>,
    red_minus_green: Vec<f32>,
    blue_minus_green: Vec<f32>,
}

impl QuadPlanes {
    fn with_capacity(width: usize, height: usize) -> Self {
        let count = width * height;
        Self {
            width,
            height,
            luma: Vec::with_capacity(count),
            red_minus_green: Vec::with_capacity(count),
            blue_minus_green: Vec::with_capacity(count),
        }
    }

    /// Собирает плоскости из готовых каналов (дисперсии и средние эталона).
    pub(crate) fn from_channels(
        width: usize,
        height: usize,
        luma: Vec<f32>,
        red_minus_green: Vec<f32>,
        blue_minus_green: Vec<f32>,
    ) -> Self {
        debug_assert!(
            [luma.len(), red_minus_green.len(), blue_minus_green.len()]
                .iter()
                .all(|&len| len == width * height)
        );
        Self {
            width,
            height,
            luma,
            red_minus_green,
            blue_minus_green,
        }
    }

    fn push_quad(&mut self, red: f32, green: f32, blue: f32) {
        // (R + 2·G + B) / 4, где 2·G — сумма двух зелёных, то есть green·2.
        self.luma.push((red + 2.0 * green + blue) * 0.25);
        self.red_minus_green.push(red - green);
        self.blue_minus_green.push(blue - green);
    }

    /// Ширина в квадратах.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Высота в квадратах.
    pub fn height(&self) -> usize {
        self.height
    }

    /// Яркость по квадратам, построчно.
    pub fn luma(&self) -> &[f32] {
        &self.luma
    }

    /// Разность R − G по квадратам.
    pub fn red_minus_green(&self) -> &[f32] {
        &self.red_minus_green
    }

    /// Разность B − G по квадратам.
    pub fn blue_minus_green(&self) -> &[f32] {
        &self.blue_minus_green
    }
}

#[cfg(test)]
#[path = "plane_tests.rs"]
mod tests;
