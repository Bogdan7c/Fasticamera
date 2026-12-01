//! Совмещение кадра с памятью в координатах ПЛОСКОСТИ.
//!
//! Модуль движения отвечает в пикселях буфера (`TargetToReference`: точка текущего кадра → где
//! она была в опорном, центр пикселя `(i, j)` — точка `(i + 0.5, j + 0.5)`). Плоскость начинается
//! с угла действительной области `o`, поэтому точка плоскости `q` — это точка буфера `q + o`, и
//! перенос в плоскости — сопряжение:
//! ```text
//! T_плоскость = Сдвиг(−o) · M · Сдвиг(+o)
//! ```
//! Чистый сдвиг сопряжение не меняет, а масштаб, поворот и проективная часть — меняют.
//!
//! «Нет ответа» никогда не превращается в «движения нет»: тождество — только по явному
//! правилу [`AlignmentUse::AssumeStatic`].

use camera_motion::{MotionAnswer, NoMotionReason, PixelDistance, TargetToReference};

use crate::params::AlignmentUse;
use crate::plane::PlaneOrigin;

/// Точка в непрерывных координатах плоскости: центр отсчёта `(x, y)` — `(x + 0.5, y + 0.5)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanePoint {
    pub x: f64,
    pub y: f64,
}

impl PlanePoint {
    /// Центр отсчёта `(x, y)` плоскости.
    pub fn sample_centre(x: u32, y: u32) -> Self {
        Self {
            x: f64::from(x) + 0.5,
            y: f64::from(y) + 0.5,
        }
    }
}

/// Гомография «точка плоскости текущего кадра → где она в плоскости памяти».
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaneTransform {
    /// Матрица по строкам: `[x_ref·w, y_ref·w, w]ᵀ = M · [x, y, 1]ᵀ`.
    matrix: [[f64; 3]; 3],
}

impl PlaneTransform {
    /// Тождественный перенос.
    pub const IDENTITY: Self = Self {
        matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };

    /// Перенос из готовой матрицы 3×3 по строкам.
    pub const fn from_matrix(matrix: [[f64; 3]; 3]) -> Self {
        Self { matrix }
    }

    /// Чистый сдвиг плоскости на `(dx, dy)`.
    pub const fn translation(dx: f64, dy: f64) -> Self {
        Self {
            matrix: translation(dx, dy),
        }
    }

    /// Перенос модуля движения (в буфере) в координатах плоскости с углом `origin`.
    pub fn from_buffer(transform: &TargetToReference, origin: PlaneOrigin) -> Self {
        let left = f64::from(origin.left);
        let top = f64::from(origin.top);
        let to_buffer = translation(left, top);
        let to_plane = translation(-left, -top);
        Self {
            matrix: multiply(&to_plane, &multiply(&transform.matrix, &to_buffer)),
        }
    }

    /// Сначала `self`, затем `after`: `after.map(self.map(p))`.
    pub fn then(&self, after: &Self) -> Self {
        Self {
            matrix: multiply(&after.matrix, &self.matrix),
        }
    }

    /// Обратная гомография (`None`, если матрица вырождена или не конечна).
    pub fn invert(&self) -> Option<Self> {
        let m = &self.matrix;
        let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
        let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
        let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
        let c10 = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
        let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
        let c12 = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);
        let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
        let c21 = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
        let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];
        let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
        if !(det.is_finite() && det.abs() > 1.0e-18) {
            return None;
        }
        let inv_det = 1.0 / det;
        let inv = [
            [c00 * inv_det, c10 * inv_det, c20 * inv_det],
            [c01 * inv_det, c11 * inv_det, c21 * inv_det],
            [c02 * inv_det, c12 * inv_det, c22 * inv_det],
        ];
        // Нормируем на правый нижний элемент, чтобы w ≈ 1 (устойчиво в f32 шейдера).
        let scale = inv[2][2];
        if !(scale.is_finite() && scale.abs() > 1.0e-18) {
            return None;
        }
        let matrix = inv.map(|row| row.map(|value| value / scale));
        matrix
            .iter()
            .flatten()
            .all(|value| value.is_finite())
            .then_some(Self { matrix })
    }

    /// Матрица по строкам — для параметров шейдера.
    pub const fn matrix(&self) -> [[f64; 3]; 3] {
        self.matrix
    }

    /// Где точка плоскости текущего кадра была в памяти. `None` — точка уходит за горизонт
    /// гомографии (`w ≤ 0`) или ответ нечисловой: памяти для неё нет.
    pub fn map(&self, point: PlanePoint) -> Option<PlanePoint> {
        let m = &self.matrix;
        let w = m[2][0] * point.x + m[2][1] * point.y + m[2][2];
        if !(w.is_finite() && w > 0.0) {
            return None;
        }
        let mapped = PlanePoint {
            x: (m[0][0] * point.x + m[0][1] * point.y + m[0][2]) / w,
            y: (m[1][0] * point.x + m[1][1] * point.y + m[1][2]) / w,
        };
        (mapped.x.is_finite() && mapped.y.is_finite()).then_some(mapped)
    }
}

/// Совмещение кадра с памятью.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameAlignment {
    /// Явное допущение «камера неподвижна» (правило [`AlignmentUse::AssumeStatic`], штатив).
    AssumedStatic,
    /// Ответ модуля движения в координатах плоскости.
    Aligned {
        /// Точка текущего кадра → где она в памяти.
        transform: PlaneTransform,
        /// Ожидаемая ошибка переноса у оптической оси, пиксели буфера (они же — пиксели плоскости).
        expected_error: PixelDistance,
    },
    /// Модуль движения не ответил; причина как есть.
    Unavailable(NoMotionReason),
}

impl FrameAlignment {
    /// Совмещение по правилу `policy`. Модуль движения спрашивается (`ask_motion`) только при
    /// [`AlignmentUse::MotionModule`]: при допущении неподвижности его ответ не нужен и не считается.
    pub fn resolve(policy: AlignmentUse, origin: PlaneOrigin, ask_motion: impl FnOnce() -> MotionAnswer) -> Self {
        match policy {
            AlignmentUse::AssumeStatic => Self::AssumedStatic,
            AlignmentUse::MotionModule => Self::from_motion(ask_motion(), origin),
        }
    }

    /// Ответ модуля движения в координатах плоскости с углом `origin`.
    pub fn from_motion(answer: MotionAnswer, origin: PlaneOrigin) -> Self {
        match answer {
            MotionAnswer::Ready(motion) => Self::Aligned {
                transform: PlaneTransform::from_buffer(&motion.transform, origin),
                expected_error: motion.expected_error,
            },
            MotionAnswer::Unavailable(reason) => Self::Unavailable(reason),
        }
    }
}

/// Матрица чистого сдвига на `(dx, dy)`.
const fn translation(dx: f64, dy: f64) -> [[f64; 3]; 3] {
    [[1.0, 0.0, dx], [0.0, 1.0, dy], [0.0, 0.0, 1.0]]
}

/// Произведение матриц 3×3 `left · right`.
fn multiply(left: &[[f64; 3]; 3], right: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut product = [[0.0; 3]; 3];
    for (row, product_row) in product.iter_mut().enumerate() {
        for (column, cell) in product_row.iter_mut().enumerate() {
            *cell = (0..3).map(|k| left[row][k] * right[k][column]).sum();
        }
    }
    product
}

#[cfg(test)]
#[path = "alignment_tests.rs"]
mod tests;
