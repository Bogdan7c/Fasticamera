//! Геометрия области внутри буфера камеры.
//!
//! Позиция отсчёта в квадрате 2×2 определяется ЕГО КООРДИНАТАМИ В БУФЕРЕ, а не в вырезке: профиль шума
//! и чёрный привязаны к буферу. Вырезки серий начинаются с чётных координат, но геометрия всё равно
//! складывает начало вырезки, чтобы не полагаться на это молча.

use camera_contract::geometry::PixelRect;
use noise_model::QuadPosition;
use serde::Serialize;

/// Прямоугольник области в координатах буфера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PlaneGeometry {
    /// Левый край в буфере.
    pub left: u32,
    /// Верхний край в буфере.
    pub top: u32,
    /// Ширина области.
    pub width: u32,
    /// Высота области.
    pub height: u32,
}

impl PlaneGeometry {
    /// Геометрия по прямоугольнику области.
    pub fn from_rect(rect: PixelRect) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            width: rect.size.width,
            height: rect.size.height,
        }
    }

    /// Сколько отсчётов в области.
    pub fn sample_count(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// Линейный индекс отсчёта `(x, y)` области.
    pub fn index(&self, x: u32, y: u32) -> usize {
        y as usize * self.width as usize + x as usize
    }

    /// Позиция отсчёта `(x, y)` области в квадрате 2×2 буфера.
    pub fn position_of(&self, x: u32, y: u32) -> QuadPosition {
        QuadPosition::of_sample(self.left + x, self.top + y)
    }
}
