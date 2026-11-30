//! Точки кадра, в которых сравниваются переносы (гироскоп, картинка, продукт), и сдвиги в них.
//!
//! Перенос — гомография, поэтому его «сдвиг» зависит от места в кадре. Чтобы сравнивать
//! честно, оба переноса всегда читаются в ОДНИХ И ТЕХ ЖЕ семи точках: центр, четыре угла
//! (края кадра — там виден поворот вокруг оси камеры и ошибка фокуса) и середины верхней и
//! нижней трети (там виден перекос затвора).

use camera_motion::{BufferPoint, TargetToReference};
use serde::Serialize;

/// Сдвиг точки кадра между кадрами, пиксели буфера: `map(p) − p` у [`TargetToReference`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Shift {
    pub x: f64,
    pub y: f64,
}

impl Shift {
    /// Длина сдвига.
    pub fn norm(self) -> f64 {
        self.x.hypot(self.y)
    }

    /// Разность сдвигов.
    pub fn minus(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }
}

/// Где в кадре читается сдвиг.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    Center,
    CornerTopLeft,
    CornerTopRight,
    CornerBottomLeft,
    CornerBottomRight,
    /// Середина верхней трети кадра (строка `H/6`).
    TopThird,
    /// Середина нижней трети кадра (строка `5H/6`).
    BottomThird,
}

impl Probe {
    /// Все точки в порядке хранения.
    pub const ALL: [Probe; 7] = [
        Probe::Center,
        Probe::CornerTopLeft,
        Probe::CornerTopRight,
        Probe::CornerBottomLeft,
        Probe::CornerBottomRight,
        Probe::TopThird,
        Probe::BottomThird,
    ];

    /// Четыре угла (края кадра).
    pub const CORNERS: [Probe; 4] = [
        Probe::CornerTopLeft,
        Probe::CornerTopRight,
        Probe::CornerBottomLeft,
        Probe::CornerBottomRight,
    ];

    fn slot(self) -> usize {
        Self::ALL.iter().position(|probe| *probe == self).unwrap_or(0)
    }
}

/// Анализируемое окно кадра в пикселях буфера: где оно начинается и какого размера.
///
/// Точки замера ставятся в координатах БУФЕРА, а не окна: ось камеры и переносы модуля движения
/// живут в буфере, и окно, начинающееся не в углу буфера (полезная область со смещением), иначе
/// сдвинуло бы все точки относительно оси.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameWindow {
    /// Левый верхний угол окна в буфере.
    pub origin: BufferPoint,
    /// Ширина окна, пиксели буфера.
    pub width: f64,
    /// Высота окна, пиксели буфера.
    pub height: f64,
}

impl FrameWindow {
    /// Окно, начинающееся в углу буфера (тесты и кадры без смещения полезной области).
    pub fn at_buffer_corner(width: f64, height: f64) -> Self {
        Self {
            origin: BufferPoint::new(0.0, 0.0),
            width,
            height,
        }
    }

    /// Середина окна в буфере.
    pub fn center(&self) -> BufferPoint {
        BufferPoint::new(self.origin.x + self.width / 2.0, self.origin.y + self.height / 2.0)
    }

    /// Половина диагонали окна: от середины до угла.
    pub fn half_diagonal(&self) -> f64 {
        self.width.hypot(self.height) / 2.0
    }
}

/// Расположение точек в кадре данного размера.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeLayout {
    points: [BufferPoint; 7],
}

impl ProbeLayout {
    /// Точки внутри окна `window`. `corner_inset_fraction` — на какую долю стороны углы отступают от
    /// края (углы на самом краю лежат вне надёжной области совмещения).
    pub fn new(window: FrameWindow, corner_inset_fraction: f64) -> Self {
        let (width, height) = (window.width, window.height);
        // Точка окна (доли его сторон) → точка буфера.
        let at = |x: f64, y: f64| BufferPoint::new(window.origin.x + x, window.origin.y + y);
        let near_x = width * corner_inset_fraction;
        let far_x = width * (1.0 - corner_inset_fraction);
        let near_y = height * corner_inset_fraction;
        let far_y = height * (1.0 - corner_inset_fraction);
        Self {
            points: [
                at(width / 2.0, height / 2.0),
                at(near_x, near_y),
                at(far_x, near_y),
                at(near_x, far_y),
                at(far_x, far_y),
                at(width / 2.0, height / 6.0),
                at(width / 2.0, height * 5.0 / 6.0),
            ],
        }
    }

    pub fn point(&self, probe: Probe) -> BufferPoint {
        self.points[probe.slot()]
    }
}

/// Сдвиги во всех точках кадра.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ProbeShifts {
    shifts: [Shift; 7],
}

impl ProbeShifts {
    /// Читает сдвиги переноса в точках раскладки.
    pub fn of(transform: &TargetToReference, layout: &ProbeLayout) -> Self {
        Self {
            shifts: Probe::ALL.map(|probe| {
                let (x, y) = transform.displacement_at(layout.point(probe));
                Shift { x, y }
            }),
        }
    }

    pub fn at(&self, probe: Probe) -> Shift {
        self.shifts[probe.slot()]
    }

    /// Поточечная разность (`self − other`).
    pub fn minus(&self, other: &Self) -> Self {
        Self {
            shifts: std::array::from_fn(|slot| self.shifts[slot].minus(other.shifts[slot])),
        }
    }

    /// Наибольшая длина сдвига среди четырёх углов.
    pub fn worst_corner_norm(&self) -> f64 {
        Probe::CORNERS
            .iter()
            .map(|probe| self.at(*probe).norm())
            .fold(0.0, f64::max)
    }

    /// Длина разности сдвигов верхней и нижней трети: насколько верх кадра сдвинут иначе, чем низ
    /// (перекос затвора, но и поворот вокруг оси камеры).
    pub fn top_minus_bottom_norm(&self) -> f64 {
        self.at(Probe::TopThird).minus(self.at(Probe::BottomThird)).norm()
    }

    /// Среднеквадратичная длина сдвигов верхней и нижней трети.
    pub fn top_bottom_rms(&self) -> f64 {
        let top = self.at(Probe::TopThird).norm();
        let bottom = self.at(Probe::BottomThird).norm();
        ((top * top + bottom * bottom) / 2.0).sqrt()
    }
}

#[cfg(test)]
#[path = "probes_tests.rs"]
mod probes_tests;
