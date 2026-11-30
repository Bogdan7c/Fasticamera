//! Зоны яркости: меры считаются отдельно для глубоких теней, теней, середины и светов, потому
//! что шумодав чаще всего ломает именно тени, а средняя по кадру цифра это прячет.
//!
//! Зона квадрата определяется по яркости ЭТАЛОНА (чистого кадра), а не по зашумлённому кадру:
//! иначе шум перекидывал бы квадраты между зонами и мера «до» и «после» мерилась бы по разным
//! множествам.

use crate::error::MetricsError;

/// Число зон.
pub const ZONE_COUNT: usize = 4;

/// Зона яркости.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// Глубокие тени: самое тёмное, где шум чтения доминирует над сигналом.
    DeepShadows,
    /// Тени.
    Shadows,
    /// Середина тонового диапазона.
    Midtones,
    /// Света.
    Highlights,
}

impl Zone {
    /// Все зоны от тёмной к светлой; порядок совпадает с `index()`.
    pub const ALL: [Zone; ZONE_COUNT] = [Zone::DeepShadows, Zone::Shadows, Zone::Midtones, Zone::Highlights];

    /// Индекс зоны в массивах отчёта.
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Умолчание: глубокие тени — ниже 0,5 % белого. Это уровень, где у типичного телефонного
/// сенсора шум чтения сравним с сигналом; стартовое число, владелец может поменять.
pub const DEFAULT_DEEP_SHADOWS_UPPER: f32 = 0.005;
/// Умолчание: тени — ниже 3 % белого (линейно; это около −5 EV от белого).
pub const DEFAULT_SHADOWS_UPPER: f32 = 0.03;
/// Умолчание: середина — ниже 25 % белого (линейно; около −2 EV, 18 % серая карта внутри).
pub const DEFAULT_MIDTONES_UPPER: f32 = 0.25;

/// Верхние границы зон в линейных нормированных единицах (0 — чёрный, 1 — белый).
/// Зона `[нижняя, верхняя)`: значение ровно на границе относится к следующей зоне.
/// Светлее верхней границы середины — света; отрицательные значения — глубокие тени.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneThresholds {
    /// Верхняя граница глубоких теней.
    pub deep_shadows_upper: f32,
    /// Верхняя граница теней.
    pub shadows_upper: f32,
    /// Верхняя граница середины.
    pub midtones_upper: f32,
}

impl Default for ZoneThresholds {
    fn default() -> Self {
        Self {
            deep_shadows_upper: DEFAULT_DEEP_SHADOWS_UPPER,
            shadows_upper: DEFAULT_SHADOWS_UPPER,
            midtones_upper: DEFAULT_MIDTONES_UPPER,
        }
    }
}

impl ZoneThresholds {
    /// Проверяет, что границы конечны и строго возрастают.
    pub fn validate(&self) -> Result<(), MetricsError> {
        let all_finite =
            self.deep_shadows_upper.is_finite() && self.shadows_upper.is_finite() && self.midtones_upper.is_finite();
        let increasing = self.deep_shadows_upper < self.shadows_upper && self.shadows_upper < self.midtones_upper;
        if all_finite && increasing {
            Ok(())
        } else {
            Err(MetricsError::InvalidZoneThresholds {
                thresholds: format!(
                    "{} / {} / {}",
                    self.deep_shadows_upper, self.shadows_upper, self.midtones_upper
                ),
            })
        }
    }

    /// Зона для значения яркости.
    pub fn classify(&self, luma: f32) -> Zone {
        if luma < self.deep_shadows_upper {
            Zone::DeepShadows
        } else if luma < self.shadows_upper {
            Zone::Shadows
        } else if luma < self.midtones_upper {
            Zone::Midtones
        } else {
            Zone::Highlights
        }
    }
}

/// Принадлежность каждого квадрата 2×2 зоне яркости плюс число квадратов в каждой зоне.
#[derive(Clone, Debug)]
pub struct ZoneMap {
    zone_of_quad: Vec<Zone>,
    quad_counts: [usize; ZONE_COUNT],
}

impl ZoneMap {
    /// Строит карту по яркости эталона (по квадратам).
    pub fn from_reference_luma(reference_luma: &[f32], thresholds: &ZoneThresholds) -> Result<Self, MetricsError> {
        thresholds.validate()?;
        let mut quad_counts = [0_usize; ZONE_COUNT];
        let zone_of_quad = reference_luma
            .iter()
            .map(|&luma| {
                let zone = thresholds.classify(luma);
                quad_counts[zone.index()] += 1;
                zone
            })
            .collect();
        Ok(Self {
            zone_of_quad,
            quad_counts,
        })
    }

    /// Зона квадрата с номером `quad_index`.
    pub fn zone_of(&self, quad_index: usize) -> Zone {
        self.zone_of_quad[quad_index]
    }

    /// Сколько квадратов попало в зону.
    pub fn quad_count(&self, zone: Zone) -> usize {
        self.quad_counts[zone.index()]
    }
}

#[cfg(test)]
#[path = "zones_tests.rs"]
mod tests;
