//! Общие помощники тестов гироскопа: синтетические кадры, показания и НЕЗАВИСИМАЯ проекция
//! 3D-точек (матрицы Родрига, не кватернионы кода).

use std::time::Duration;

use camera_contract::capture_result::SensorTimestamp;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};

use crate::config::GyroConfig;
use crate::geometry::{CameraGeometry, CameraGeometrySpec, GyroAxes, OpticalStabilization};
use crate::timing::{FrameTiming, FrameTimingParts};
use crate::units::{BufferPoint, ClockOffset};

pub const FOCAL_PX: f64 = 1651.0;
pub const FRAME_ROWS: u32 = 3072;
pub const FRAME_COLUMNS: f64 = 4096.0;
/// Шаг показаний 400 Гц.
pub const SAMPLE_STEP_NANOS: i64 = 2_500_000;
pub const MS: i64 = 1_000_000;

/// Оси устройства = оси камеры (для проверок самой математики).
pub fn identity_axes() -> GyroAxes {
    GyroAxes::from_matrix([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]).expect("единичная матрица — поворот")
}

/// Геометрия теста без поправки часов.
pub fn geometry_with(axes: GyroAxes) -> CameraGeometry {
    geometry_with_clock(axes, ClockOffset::ZERO)
}

/// Геометрия теста с поправкой часов `clock_offset`.
pub fn geometry_with_clock(axes: GyroAxes, clock_offset: ClockOffset) -> CameraGeometry {
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: FOCAL_PX,
        principal_point: BufferPoint::new(FRAME_COLUMNS / 2.0, f64::from(FRAME_ROWS) / 2.0),
        gyro_axes: axes,
        stabilization: OpticalStabilization::Absent,
        clock_offset,
    })
    .expect("геометрия теста годна")
}

pub fn config_with(bands: u32) -> GyroConfig {
    GyroConfig {
        max_gap: Duration::from_millis(10),
        rolling_shutter_bands: bands,
    }
}

pub fn frame(start_nanos: i64, exposure_ms: u64, skew_ms: u64) -> FrameTiming {
    FrameTiming::new(FrameTimingParts {
        exposure_start: SensorTimestamp::from_nanos(start_nanos),
        exposure: Duration::from_millis(exposure_ms),
        readout_skew: Duration::from_millis(skew_ms),
        rows: FRAME_ROWS,
    })
    .expect("время кадра теста годно")
}

pub fn sample(time_nanos: i64, velocity: [f64; 3]) -> GyroSample {
    GyroSample {
        time: BoottimeNanos::from_nanos(time_nanos),
        velocity: AngularVelocity {
            x_rad_per_s: velocity[0] as f32,
            y_rad_per_s: velocity[1] as f32,
            z_rad_per_s: velocity[2] as f32,
        },
    }
}

/// Показания 400 Гц на `[from, to]` с заданной функцией скорости от времени (нс).
pub fn samples_400hz(from_nanos: i64, to_nanos: i64, velocity_at: impl Fn(i64) -> [f64; 3]) -> Vec<GyroSample> {
    (from_nanos..=to_nanos)
        .step_by(SAMPLE_STEP_NANOS as usize)
        .map(|time| sample(time, velocity_at(time)))
        .collect()
}

pub type Matrix = [[f64; 3]; 3];

/// Поворот на `|v|` вокруг оси `v` по формуле Родрига (независимо от кватернионов кода).
pub fn rodrigues(rotation: [f64; 3]) -> Matrix {
    let angle = rotation.iter().map(|c| c * c).sum::<f64>().sqrt();
    if angle == 0.0 {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let [ax, ay, az] = [rotation[0] / angle, rotation[1] / angle, rotation[2] / angle];
    let (s, c) = angle.sin_cos();
    let t = 1.0 - c;
    [
        [t * ax * ax + c, t * ax * ay - s * az, t * ax * az + s * ay],
        [t * ax * ay + s * az, t * ay * ay + c, t * ay * az - s * ax],
        [t * ax * az - s * ay, t * ay * az + s * ax, t * az * az + c],
    ]
}

pub fn mul_vec(m: &Matrix, v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|row| (0..3).map(|k| m[row][k] * v[k]).sum())
}

pub fn mul_mat(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|row| std::array::from_fn(|col| (0..3).map(|k| a[row][k] * b[k][col]).sum()))
}

pub fn transpose(m: &Matrix) -> Matrix {
    std::array::from_fn(|row| std::array::from_fn(|col| m[col][row]))
}

/// Пиксель, в который камера с ориентацией `orientation` (камера→мир) проецирует точку мира.
pub fn project(orientation: &Matrix, world: [f64; 3]) -> BufferPoint {
    let [x, y, z] = mul_vec(&transpose(orientation), world);
    BufferPoint::new(
        FOCAL_PX * x / z + FRAME_COLUMNS / 2.0,
        FOCAL_PX * y / z + f64::from(FRAME_ROWS) / 2.0,
    )
}

/// Луч (направление) камеры на пикселе цели.
pub fn pixel_ray(pixel: BufferPoint) -> [f64; 3] {
    [
        (pixel.x - FRAME_COLUMNS / 2.0) / FOCAL_PX,
        (pixel.y - f64::from(FRAME_ROWS) / 2.0) / FOCAL_PX,
        1.0,
    ]
}

/// Центр и углы кадра.
pub fn probe_points() -> [BufferPoint; 5] {
    [
        BufferPoint::new(FRAME_COLUMNS / 2.0, f64::from(FRAME_ROWS) / 2.0),
        BufferPoint::new(0.5, 0.5),
        BufferPoint::new(FRAME_COLUMNS - 0.5, 0.5),
        BufferPoint::new(0.5, f64::from(FRAME_ROWS) - 0.5),
        BufferPoint::new(FRAME_COLUMNS - 0.5, f64::from(FRAME_ROWS) - 0.5),
    ]
}
