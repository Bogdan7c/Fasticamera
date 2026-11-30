//! Кольца по расстоянию от центра кадра: отношение «сдвиг плитки по картинке / сдвиг по гироскопу»
//! отдельно для центра, середины и края кадра.
//!
//! Зачем. Если у объектива есть бочкообразная дисторсия, а модель камеры — точечная (рамка без искажений),
//! то местное увеличение падает к краю: гироскоп (точечная модель) обещает у края больше сдвига, чем
//! видит картинка, и отношение уменьшается с радиусом при ЛЮБОМ движении. Параллакс (телефон сдвигается
//! вместе с поворотом) к радиусу не привязан: он меняет сдвиги плиток в зависимости от глубины сцены.
//! Поэтому два вывода различимы: радиальная закономерность в кольцах — дисторсия, разброс плиток вокруг
//! общей гомографии, растущий с движением, — параллакс (см. [`ScatterVsMotion`]).
//!
//! Данные берутся с совмещения «с нуля» (без подсказки): плитки меряются независимо от гироскопа.

use camera_motion::image_align::{ImageFit, TileState};
use camera_motion::{BufferPoint, TargetToReference};
use serde::Serialize;

use crate::probes::Shift;

/// Одна измеренная плитка: где лежит и что показали картинка и гироскоп.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TileSample {
    /// Расстояние плитки от центра кадра, доля половины диагонали (0 — центр, 1 — угол).
    pub radius_fraction: f64,
    /// Сдвиг плитки по гироскопу (перенос в центре плитки).
    pub gyro: Shift,
    /// Сдвиг плитки по картинке.
    pub image: Shift,
}

/// Кольцо кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ring {
    Center,
    Middle,
    Edge,
}

impl Ring {
    pub const ALL: [Ring; 3] = [Ring::Center, Ring::Middle, Ring::Edge];
}

/// Границы колец по доле радиуса: центр — меньше `inner`, край — не меньше `outer`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RingBounds {
    pub inner: f64,
    pub outer: f64,
}

impl RingBounds {
    pub fn ring_of(&self, radius_fraction: f64) -> Ring {
        if radius_fraction < self.inner {
            Ring::Center
        } else if radius_fraction < self.outer {
            Ring::Middle
        } else {
            Ring::Edge
        }
    }
}

/// Кольцо с его отношением.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct RingRatio {
    pub ring: Ring,
    /// Плиток в кольце (по всем парам).
    pub tiles: usize,
    /// `Σ(картинка·гироскоп) / Σ(гироскоп·гироскоп)` через ноль; `None` — гироскоп почти не двигался.
    pub image_over_gyro: Option<f64>,
}

/// Сдвиги согласных плиток пары с гироскопом: по плиткам совмещения «с нуля».
///
/// `gyro_transform` — перенос гироскопа; `frame_center` и `half_diagonal` задают радиус.
pub fn collect_samples(
    free_fit: &ImageFit,
    gyro_transform: &TargetToReference,
    frame_center: BufferPoint,
    half_diagonal: f64,
) -> Vec<TileSample> {
    free_fit
        .tiles
        .iter()
        .filter_map(|tile| match tile.state {
            // Подсказка совмещения «с нуля» — единичный перенос, поэтому поправка и есть сдвиг плитки.
            TileState::Inlier { offset_px, .. } => Some((tile.center, offset_px)),
            _ => None,
        })
        .map(|(center, (image_x, image_y))| {
            let (gyro_x, gyro_y) = gyro_transform.displacement_at(center);
            TileSample {
                radius_fraction: center.distance_to(frame_center).pixels() / half_diagonal,
                gyro: Shift { x: gyro_x, y: gyro_y },
                image: Shift { x: image_x, y: image_y },
            }
        })
        .collect()
}

/// Отношение «картинка / гироскоп» по кольцам.
pub fn ring_ratios(samples: &[TileSample], bounds: &RingBounds, min_gyro_energy: f64) -> Vec<RingRatio> {
    Ring::ALL
        .iter()
        .map(|&ring| {
            let in_ring: Vec<&TileSample> = samples
                .iter()
                .filter(|sample| bounds.ring_of(sample.radius_fraction) == ring)
                .collect();
            let cross: f64 = in_ring
                .iter()
                .map(|sample| sample.image.x * sample.gyro.x + sample.image.y * sample.gyro.y)
                .sum();
            let energy: f64 = in_ring
                .iter()
                .map(|sample| sample.gyro.x.powi(2) + sample.gyro.y.powi(2))
                .sum();
            RingRatio {
                ring,
                tiles: in_ring.len(),
                image_over_gyro: (energy > min_gyro_energy).then(|| cross / energy),
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "tile_rings_tests.rs"]
mod tile_rings_tests;
