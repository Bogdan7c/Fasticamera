//! Перенос между кадрами: для точки кадра-цели — где она была в опорном кадре.
//!
//! Направление выбрано под потребителей: чтобы положить опорный (прошлый) кадр на цель (текущий),
//! для каждого пикселя цели нужно знать, откуда читать в опорном. Так работают и временной слой
//! шумодава, и вид «Совмещение» на стенде, и будущий стабилизатор.
//!
//! Форма — гомография 3×3 в пикселях буфера: поворот камеры даёт её точно (`K·Rᵀ·K⁻¹`), сдвиг
//! линзы стабилизации и линейный перекос затвора — её частный случай (аффинная часть). Одна
//! матрица на кадр; хватает ли её по высоте кадра (перекос затвора), проверяет замер 04.

use serde::{Deserialize, Serialize};

use crate::matrix3::multiply;
use crate::units::BufferPoint;

/// Гомография «точка цели → точка опорного кадра» в пикселях буфера.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TargetToReference {
    /// Матрица по строкам: `[x_ref·w, y_ref·w, w]ᵀ = M · [x, y, 1]ᵀ`.
    pub matrix: [[f64; 3]; 3],
}

impl TargetToReference {
    /// Кадры совпадают.
    pub const IDENTITY: Self = Self {
        matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };

    /// Чистый сдвиг: точка цели `p` была в опорном кадре в `p + (dx, dy)`.
    pub const fn translation(dx: f64, dy: f64) -> Self {
        Self {
            matrix: [[1.0, 0.0, dx], [0.0, 1.0, dy], [0.0, 0.0, 1.0]],
        }
    }

    /// Где точка цели была в опорном кадре.
    pub fn map(&self, target: BufferPoint) -> BufferPoint {
        let m = &self.matrix;
        let w = m[2][0] * target.x + m[2][1] * target.y + m[2][2];
        let x = m[0][0] * target.x + m[0][1] * target.y + m[0][2];
        let y = m[1][0] * target.x + m[1][1] * target.y + m[1][2];
        BufferPoint::new(x / w, y / w)
    }

    /// Смещение точки цели: `map(p) − p` (насколько точка «уехала» между кадрами, с обратным знаком).
    pub fn displacement_at(&self, target: BufferPoint) -> (f64, f64) {
        let reference = self.map(target);
        (reference.x - target.x, reference.y - target.y)
    }

    /// Сначала `self`, затем поправка `after`, заданная в координатах опорного кадра:
    /// `after.map(self.map(p))`. Так уточнение по картинке ложится поверх подсказки гироскопа.
    pub fn then(&self, after: &Self) -> Self {
        Self {
            matrix: multiply(&after.matrix, &self.matrix),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_moves_every_point_by_the_same_amount() {
        let shift = TargetToReference::translation(2.5, -1.0);
        let mapped = shift.map(BufferPoint::new(100.0, 40.0));
        assert_eq!(mapped, BufferPoint::new(102.5, 39.0));
        assert_eq!(shift.displacement_at(BufferPoint::new(7.0, 9.0)), (2.5, -1.0));
    }

    #[test]
    fn then_applies_the_correction_after_the_seed() {
        let seed = TargetToReference::translation(3.0, 0.0);
        let correction = TargetToReference {
            // Масштаб ×2 относительно начала координат опорного кадра.
            matrix: [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 1.0]],
        };
        let combined = seed.then(&correction);
        // (1, 1) → сдвиг → (4, 1) → масштаб → (8, 2); обратный порядок дал бы (5, 2).
        assert_eq!(combined.map(BufferPoint::new(1.0, 1.0)), BufferPoint::new(8.0, 2.0));
    }

    #[test]
    fn projective_row_divides_by_w() {
        let projective = TargetToReference {
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.001, 0.0, 1.0]],
        };
        let mapped = projective.map(BufferPoint::new(1000.0, 500.0));
        assert!(
            (mapped.x - 500.0).abs() < 1e-9 && (mapped.y - 250.0).abs() < 1e-9,
            "{mapped:?}"
        );
    }
}
