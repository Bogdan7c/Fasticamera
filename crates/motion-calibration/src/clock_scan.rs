//! Сдвиг часов гироскопа: для каждой пробной поправки считается остаток «гироскоп против картинки»
//! в центре кадра по всем парам серии; лучшая поправка — та, где медиана остатка наименьшая.
//!
//! Картинка здесь — «правда», не зависящая от часов; гироскоп пересчитывается заново на каждую
//! поправку. Поправка абсолютная (прибавляется к времени строк целиком), а не добавка к профилю.

use camera_motion::gyro::{self, GyroPrediction};
use camera_motion::{BufferPoint, CameraGeometry, ClockOffset, FrameTiming, GyroConfig};
use serde::Serialize;
use shell_contract::motion::GyroSample;

use crate::probes::Shift;
use crate::settings::ClockScanRange;
use crate::stats::median;

/// Копит остатки по поправкам, пара за парой.
pub struct ClockScanner {
    candidates_ms: Vec<f64>,
    /// По каждой поправке — остатки центра (px) по парам.
    residuals: Vec<Vec<f64>>,
}

/// Результат перебора.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum ClockScanResult {
    Estimated {
        /// Лучшая поправка (абсолютная), мс.
        best_offset_ms: f64,
        /// Медиана остатка центра при лучшей поправке, px.
        median_residual_at_best_px: f64,
        /// То же при поправке, ближайшей к нулю.
        median_residual_at_zero_px: f64,
        /// Сколько пар участвовало.
        pairs_used: usize,
        /// Минимум на краю диапазона: настоящий сдвиг может лежать за ним.
        at_range_edge: bool,
    },
    NotEstimated {
        reason: String,
    },
}

impl ClockScanner {
    pub fn new(range: &ClockScanRange) -> Self {
        let candidates_ms = range.candidates_ms();
        let residuals = vec![Vec::new(); candidates_ms.len()];
        Self {
            candidates_ms,
            residuals,
        }
    }

    /// Добавляет пару: перебирает поправки и сравнивает сдвиг центра по гироскопу со сдвигом по картинке.
    /// Пара берётся, только если гироскоп покрыл её при КАЖДОЙ поправке: иначе наборы пар у разных
    /// поправок различались бы и медианы нельзя было бы сравнивать.
    pub fn observe(&mut self, observation: &ScanObservation<'_>) {
        let mut pair_residuals = Vec::with_capacity(self.candidates_ms.len());
        for candidate_ms in &self.candidates_ms {
            let mut config = *observation.base_config;
            config.rolling_shutter_bands = 1;
            // Пробная поправка АБСОЛЮТНАЯ: она заменяет поправку профиля в геометрии, а не прибавляется к ней.
            let geometry = observation
                .geometry
                .with_clock_offset(ClockOffset::from_nanos((candidate_ms * 1e6).round() as i64));
            let prediction = gyro::predict(
                &geometry,
                &config,
                observation.reference,
                observation.target,
                observation.samples,
            );
            let GyroPrediction::Ready(motion) = prediction else {
                return;
            };
            let (x, y) = motion.transform.displacement_at(observation.center);
            pair_residuals.push(Shift { x, y }.minus(observation.image_center).norm());
        }
        for (bucket, residual) in self.residuals.iter_mut().zip(pair_residuals) {
            bucket.push(residual);
        }
    }

    /// Выбирает лучшую поправку по наименьшей медиане остатка центра.
    pub fn finish(&self) -> ClockScanResult {
        let pairs_used = self.residuals.first().map_or(0, Vec::len);
        if pairs_used == 0 {
            return ClockScanResult::NotEstimated {
                reason: "ни одной пары, где гироскоп покрывает интервал при всех пробных поправках".to_owned(),
            };
        }
        let medians: Vec<Option<f64>> = self.residuals.iter().map(|bucket| median(bucket)).collect();
        let Some((best_index, best_median)) = medians
            .iter()
            .enumerate()
            .filter_map(|(index, value)| value.map(|value| (index, value)))
            .min_by(|left, right| left.1.total_cmp(&right.1))
        else {
            return ClockScanResult::NotEstimated {
                reason: "остатки не числа".to_owned(),
            };
        };
        let zero_index = self
            .candidates_ms
            .iter()
            .enumerate()
            .min_by(|left, right| left.1.abs().total_cmp(&right.1.abs()))
            .map_or(0, |(index, _)| index);
        ClockScanResult::Estimated {
            best_offset_ms: self.candidates_ms[best_index],
            median_residual_at_best_px: best_median,
            median_residual_at_zero_px: medians[zero_index].unwrap_or(f64::NAN),
            pairs_used,
            at_range_edge: best_index == 0 || best_index + 1 == self.candidates_ms.len(),
        }
    }
}

/// Одна пара для перебора часов.
pub struct ScanObservation<'a> {
    pub geometry: &'a CameraGeometry,
    /// Настройки гироскопа продукта; перебор меняет в них только число полос (поправка часов — в геометрии).
    pub base_config: &'a GyroConfig,
    pub reference: &'a FrameTiming,
    pub target: &'a FrameTiming,
    pub samples: &'a [GyroSample],
    pub center: BufferPoint,
    /// Сдвиг центра по картинке — «правда».
    pub image_center: Shift,
}

#[cfg(test)]
#[path = "clock_scan_tests.rs"]
mod clock_scan_tests;
