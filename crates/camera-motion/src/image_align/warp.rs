//! Перенос опорного кадра на сетку цели: «каким был бы опорный уровень, если положить его на цель».
//!
//! Нужен потребителям ответа (вид «Совмещение» стенда, замер движущегося в `motion-calibration`),
//! чтобы они не держали свои копии билинейного чтения с разными правилами края. Правило одно —
//! то же, что у самого совмещения (`sampling`): читать можно между центрами крайних пикселей
//! включительно; за ними второго соседа для интерполяции нет, и точка — «вне опорного кадра»
//! (отдельное значение, не ноль и не NaN).

use super::LumaLevel;
use crate::transform::TargetToReference;
use crate::units::BufferPoint;

/// Значение перенесённого опорного уровня в одном пикселе цели.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WarpedSample {
    /// Опорная точка внутри кадра: билинейное значение яркости.
    Inside(f32),
    /// Опорная точка вне опорного кадра (или перенос дал не число): сравнивать не с чем.
    OutsideReference,
}

impl WarpedSample {
    /// Значение, если точка внутри опорного кадра.
    pub fn value(self) -> Option<f32> {
        match self {
            Self::Inside(value) => Some(value),
            Self::OutsideReference => None,
        }
    }
}

/// Опорный уровень, перенесённый на сетку пикселей уровня цели (по строкам, без шага).
#[derive(Debug, Clone, PartialEq)]
pub struct WarpedLevel {
    pub width: u32,
    pub height: u32,
    pub samples: Vec<WarpedSample>,
}

impl WarpedLevel {
    /// Значение в пикселе `(column, row)` сетки цели; `None` — вне сетки.
    pub fn at(&self, column: u32, row: u32) -> Option<WarpedSample> {
        if column >= self.width || row >= self.height {
            return None;
        }
        self.samples
            .get(row as usize * self.width as usize + column as usize)
            .copied()
    }
}

impl LumaLevel {
    /// Билинейное значение уровня в точке буфера `point`; `None` — точка вне уровня (правило края —
    /// в шапке файла) или не число. Начало мозаики и масштаб уровня учитываются.
    pub fn bilinear_at_buffer_point(&self, point: BufferPoint) -> Option<f64> {
        let (u, v) = self.buffer_to_index(point);
        self.sample_bilinear(u, v).map(|sample| sample.value)
    }
}

/// Переносит уровень `reference` на сетку уровня `target` по переносу `target_to_reference`: для
/// центра каждого пикселя цели читается опорный уровень в точке `target_to_reference.map(центр)`.
/// Уровни могут быть разного масштаба и с разным началом мозаики — всё считается в пикселях буфера.
pub fn warp_reference_onto_target(
    reference: &LumaLevel,
    target: &LumaLevel,
    target_to_reference: &TargetToReference,
) -> WarpedLevel {
    let mut samples = Vec::with_capacity(target.width as usize * target.height as usize);
    for row in 0..target.height as usize {
        for column in 0..target.width as usize {
            let reference_point = target_to_reference.map(target.pixel_center_in_buffer(column, row));
            let sample = match reference.bilinear_at_buffer_point(reference_point) {
                Some(value) => WarpedSample::Inside(value as f32),
                None => WarpedSample::OutsideReference,
            };
            samples.push(sample);
        }
    }
    WarpedLevel {
        width: target.width,
        height: target.height,
        samples,
    }
}
