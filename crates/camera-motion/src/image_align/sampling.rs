//! Чтение уровня пирамиды в дробной точке: билинейное значение и градиент.
//!
//! Координаты — «индексные»: целое число — центр пикселя, то есть пиксель `i` лежит в `u = i`
//! (в буфере его центр `начало мозаики + (i + 0,5)·масштаб`). Вне уровня читать нельзя: вместо нулей возвращается
//! `None`, чтобы вызывающий код исключил точку из суммы, а не принял «чёрное за сцену».

use super::LumaLevel;
use crate::units::BufferPoint;

/// Значение уровня в точке и производные по `u` и `v` (на пиксель уровня).
#[derive(Debug, Clone, Copy)]
pub(super) struct LevelSample {
    pub value: f64,
    pub gradient_u: f64,
    pub gradient_v: f64,
    /// Доли внутри клетки 2×2 (0…1): от них зависит, насколько билинейное чтение «сглаживает» шум.
    pub fraction_u: f64,
    pub fraction_v: f64,
}

impl LumaLevel {
    /// Центр пикселя `(column, row)` уровня в пикселях буфера: `начало + (i + 0,5)·масштаб`.
    pub fn pixel_center_in_buffer(&self, column: usize, row: usize) -> BufferPoint {
        let scale = self.buffer_px_per_pixel;
        BufferPoint::new(
            self.origin_in_buffer.x + (column as f64 + 0.5) * scale,
            self.origin_in_buffer.y + (row as f64 + 0.5) * scale,
        )
    }

    /// Точка буфера → индексные координаты уровня (целое число — центр пикселя).
    pub fn buffer_to_index(&self, point: BufferPoint) -> (f64, f64) {
        let scale = self.buffer_px_per_pixel;
        (
            (point.x - self.origin_in_buffer.x) / scale - 0.5,
            (point.y - self.origin_in_buffer.y) / scale - 0.5,
        )
    }

    /// Билинейное чтение в точке `(u, v)`; `None`, если точка (или её соседи) вне уровня либо
    /// не число. Градиент — производная самой билинейной поверхности: ровно то, что нужно
    /// Гауссу–Ньютону, чтобы шаг согласовывался с тем, что мы читаем.
    pub(super) fn sample_bilinear(&self, u: f64, v: f64) -> Option<LevelSample> {
        let width = self.width as usize;
        let height = self.height as usize;
        if width < 2 || height < 2 {
            return None;
        }
        let max_u = (width - 1) as f64;
        let max_v = (height - 1) as f64;
        // Сравнения с NaN ложны, поэтому «не число» тоже уходит в `None`.
        if !(u >= 0.0 && u <= max_u && v >= 0.0 && v <= max_v) {
            return None;
        }
        // Правый/нижний край (u == max_u) читаем из последней клетки с долей 1.
        let left = (u.floor() as usize).min(width - 2);
        let top = (v.floor() as usize).min(height - 2);
        let fraction_u = u - left as f64;
        let fraction_v = v - top as f64;

        let top_left = f64::from(self.pixels[top * width + left]);
        let top_right = f64::from(self.pixels[top * width + left + 1]);
        let bottom_left = f64::from(self.pixels[(top + 1) * width + left]);
        let bottom_right = f64::from(self.pixels[(top + 1) * width + left + 1]);

        let top_blend = top_left + fraction_u * (top_right - top_left);
        let bottom_blend = bottom_left + fraction_u * (bottom_right - bottom_left);
        Some(LevelSample {
            value: top_blend + fraction_v * (bottom_blend - top_blend),
            gradient_u: (1.0 - fraction_v) * (top_right - top_left) + fraction_v * (bottom_right - bottom_left),
            gradient_v: bottom_blend - top_blend,
            fraction_u,
            fraction_v,
        })
    }
}
