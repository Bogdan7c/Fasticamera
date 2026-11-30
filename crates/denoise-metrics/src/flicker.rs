//! Мерцание: разброс от кадра к кадру на неподвижной сцене. Кадры серии подаются по порядку;
//! мера считается для «до» и «после» отдельно двумя накопителями, чтобы было видно, во сколько
//! раз шумодав уменьшил или увеличил мерцание (мерцает чаще всего адаптивный шумодав,
//! у которого сила меняется от кадра к кадру).

use crate::error::MetricsError;
use crate::measurement::{Measurement, Unavailable};
use crate::plane::{MosaicPlane, PlaneShape, QuadPlanes};
use crate::reference::CleanReference;
use crate::zones::{ZONE_COUNT, Zone, ZoneMap, ZoneThresholds};

/// Мерцание одной зоны.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneFlicker {
    /// Среднеквадратичное изменение яркости квадрата между соседними кадрами. Для чистого
    /// шума с СКО σ это σ·√2; рост сверх этого — мерцание обработки или освещения.
    pub luma_rms_change: f64,
    /// То же для цвета (среднеквадратичное по R − G и B − G).
    pub color_rms_change: f64,
    /// Среднеквадратичное изменение СРЕДНЕЙ яркости зоны между соседними кадрами: общий
    /// «моргающий» сдвиг, который шум квадратов почти не создаёт (он усредняется).
    pub luma_common_mode_rms: f64,
}

/// Результат серии: мерцание по зонам.
#[derive(Clone, Debug, PartialEq)]
pub struct FlickerReport {
    /// Сколько пар соседних кадров участвовало.
    pub frame_pairs: usize,
    zones: [Measurement<ZoneFlicker>; ZONE_COUNT],
}

impl FlickerReport {
    /// Мерцание зоны или «нет отсчётов».
    pub fn zone(&self, zone: Zone) -> &Measurement<ZoneFlicker> {
        &self.zones[zone.index()]
    }

    /// Во сколько раз яркостное мерцание этого отчёта («после») больше, чем у `before`:
    /// меньше 1 — шумодав успокоил, больше 1 — раскачал.
    pub fn luma_change_ratio(&self, before: &FlickerReport, zone: Zone) -> Measurement<f64> {
        match (self.zone(zone), before.zone(zone)) {
            (Measurement::Value(after), Measurement::Value(before)) => {
                if before.luma_rms_change > 0.0 {
                    Measurement::Value(after.luma_rms_change / before.luma_rms_change)
                } else {
                    Measurement::Unavailable(Unavailable::NoNoiseBefore)
                }
            }
            _ => Measurement::Unavailable(Unavailable::NoSamples),
        }
    }
}

/// Накопитель мерцания: помнит предыдущий кадр и суммы разностей по зонам.
pub struct FlickerAccumulator {
    shape: PlaneShape,
    zone_map: ZoneMap,
    previous: Option<QuadPlanes>,
    frame_pairs: usize,
    luma_change_squares: [f64; ZONE_COUNT],
    color_change_squares: [f64; ZONE_COUNT],
    common_mode_squares: [f64; ZONE_COUNT],
}

impl FlickerAccumulator {
    /// Накопитель; зоны берутся по яркости эталона той же сцены.
    pub fn new(reference: &CleanReference, thresholds: &ZoneThresholds) -> Result<Self, MetricsError> {
        Ok(Self {
            shape: reference.shape(),
            zone_map: ZoneMap::from_reference_luma(reference.mean_quads().luma(), thresholds)?,
            previous: None,
            frame_pairs: 0,
            luma_change_squares: [0.0; ZONE_COUNT],
            color_change_squares: [0.0; ZONE_COUNT],
            common_mode_squares: [0.0; ZONE_COUNT],
        })
    }

    /// Подаёт очередной кадр серии (по порядку съёмки).
    pub fn add_frame(&mut self, frame: &MosaicPlane) -> Result<(), MetricsError> {
        self.shape.ensure_matches(frame.shape())?;
        let current = frame.to_quads();
        if let Some(previous) = self.previous.take() {
            self.accumulate_pair(&previous, &current);
            self.frame_pairs += 1;
        }
        self.previous = Some(current);
        Ok(())
    }

    fn accumulate_pair(&mut self, previous: &QuadPlanes, current: &QuadPlanes) {
        let mut luma_change_sums = [0.0_f64; ZONE_COUNT];
        for quad_index in 0..previous.luma().len() {
            let zone_index = self.zone_map.zone_of(quad_index).index();
            let luma_change = f64::from(current.luma()[quad_index] - previous.luma()[quad_index]);
            let red_change = f64::from(current.red_minus_green()[quad_index] - previous.red_minus_green()[quad_index]);
            let blue_change =
                f64::from(current.blue_minus_green()[quad_index] - previous.blue_minus_green()[quad_index]);
            luma_change_sums[zone_index] += luma_change;
            self.luma_change_squares[zone_index] += luma_change * luma_change;
            self.color_change_squares[zone_index] += 0.5 * (red_change * red_change + blue_change * blue_change);
        }
        for zone in Zone::ALL {
            let quad_count = self.zone_map.quad_count(zone);
            if quad_count > 0 {
                let mean_change = luma_change_sums[zone.index()] / quad_count as f64;
                self.common_mode_squares[zone.index()] += mean_change * mean_change;
            }
        }
    }

    /// Завершает серию. Нужно не меньше двух кадров (хотя бы одна пара).
    pub fn finish(self) -> Result<FlickerReport, MetricsError> {
        if self.frame_pairs == 0 {
            return Err(MetricsError::TooFewFlickerFrames {
                frames: usize::from(self.previous.is_some()),
            });
        }
        let pairs = self.frame_pairs as f64;
        let zones = Zone::ALL.map(|zone| {
            let quad_count = self.zone_map.quad_count(zone);
            if quad_count == 0 {
                return Measurement::Unavailable(Unavailable::NoSamples);
            }
            let observations = quad_count as f64 * pairs;
            Measurement::Value(ZoneFlicker {
                luma_rms_change: (self.luma_change_squares[zone.index()] / observations).sqrt(),
                color_rms_change: (self.color_change_squares[zone.index()] / observations).sqrt(),
                luma_common_mode_rms: (self.common_mode_squares[zone.index()] / pairs).sqrt(),
            })
        });
        Ok(FlickerReport {
            frame_pairs: self.frame_pairs,
            zones,
        })
    }
}

#[cfg(test)]
#[path = "flicker_tests.rs"]
mod tests;
