//! Показания гироскопа серии целиком и их выборка вокруг пары кадров.

use serde::Serialize;
use shell_contract::motion::GyroSample;

/// Показания гироскопа, отсортированные по времени.
#[derive(Debug, Clone, Default)]
pub struct GyroTrack {
    samples: Vec<GyroSample>,
}

/// Что гироскоп говорит о движении серии в целом (оси устройства).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct GyroMotionFacts {
    /// Среднеквадратичная угловая скорость, рад/с.
    pub rms_rad_per_s: Option<f64>,
    /// Наибольшая угловая скорость, рад/с.
    pub peak_rad_per_s: Option<f64>,
    /// Модуль итогового поворота за серию (сумма скорость × шаг по осям устройства), градусы.
    pub net_rotation_degrees: Option<f64>,
}

impl GyroTrack {
    /// Сортирует показания по времени (формат серии гарантирует порядок, но замер не полагается).
    pub fn new(mut samples: Vec<GyroSample>) -> Self {
        samples.sort_by_key(|sample| sample.time);
        Self { samples }
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Показания с меткой в `[from_nanos, to_nanos]` (шкала `CLOCK_BOOTTIME`).
    pub fn between(&self, from_nanos: f64, to_nanos: f64) -> &[GyroSample] {
        let start = self
            .samples
            .partition_point(|sample| (sample.time.as_nanos() as f64) < from_nanos);
        let end = self
            .samples
            .partition_point(|sample| (sample.time.as_nanos() as f64) <= to_nanos);
        &self.samples[start..end.max(start)]
    }

    /// Сводка движения по показаниям интервала.
    pub fn motion_facts(&self, from_nanos: f64, to_nanos: f64) -> GyroMotionFacts {
        let window = self.between(from_nanos, to_nanos);
        if window.len() < 2 {
            return GyroMotionFacts {
                rms_rad_per_s: None,
                peak_rad_per_s: None,
                net_rotation_degrees: None,
            };
        }
        let speed = |sample: &GyroSample| {
            let velocity = sample.velocity;
            f64::from(velocity.x_rad_per_s)
                .hypot(f64::from(velocity.y_rad_per_s))
                .hypot(f64::from(velocity.z_rad_per_s))
        };
        let mean_square = window.iter().map(|sample| speed(sample).powi(2)).sum::<f64>() / window.len() as f64;
        let peak = window.iter().map(speed).fold(0.0, f64::max);
        let mut net = [0.0f64; 3];
        for pair in window.windows(2) {
            let step_seconds = (pair[1].time.as_nanos() - pair[0].time.as_nanos()) as f64 * 1e-9;
            net[0] += f64::from(pair[0].velocity.x_rad_per_s) * step_seconds;
            net[1] += f64::from(pair[0].velocity.y_rad_per_s) * step_seconds;
            net[2] += f64::from(pair[0].velocity.z_rad_per_s) * step_seconds;
        }
        GyroMotionFacts {
            rms_rad_per_s: Some(mean_square.sqrt()),
            peak_rad_per_s: Some(peak),
            net_rotation_degrees: Some(net[0].hypot(net[1]).hypot(net[2]).to_degrees()),
        }
    }
}

#[cfg(test)]
#[path = "gyro_track_tests.rs"]
mod gyro_track_tests;
