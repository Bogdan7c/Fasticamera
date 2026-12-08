//! Общие заготовки для интеграционных тестов `video-stabilization`.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, reason = "общий тестовый стенд")]

use std::time::Duration;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::{CameraId, LensFacing};
use camera_motion::{
    BufferPoint, CameraGeometry, CameraGeometrySpec, ClockOffset, FrameTiming, FrameTimingParts, GyroAxes,
    OpticalStabilization, StreamEpoch, StreamKey,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};
use video_stabilization::WarpGrid;
use video_stabilization::rotation::UnitQuat;

pub const FRAME_DT_NS: i64 = 16_666_667; // 60 fps
pub const GYRO_DT_NS: i64 = 2_500_000; // 400 Hz
pub const CLOCK_OFFSET_NS: i64 = 3_000_000; // +3 мс по профилю CPH2447

pub fn main_camera_geometry(ois: OpticalStabilization) -> CameraGeometry {
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: 2865.85,
        principal_point: BufferPoint::new(2040.3, 1515.4),
        gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
        stabilization: ois,
        clock_offset: ClockOffset::from_nanos(CLOCK_OFFSET_NS),
    })
    .expect("main geometry")
}

pub fn ultrawide_camera_geometry() -> CameraGeometry {
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: 1651.3,
        principal_point: BufferPoint::new(1951.0, 1494.8),
        gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
        stabilization: OpticalStabilization::Absent,
        clock_offset: ClockOffset::from_nanos(CLOCK_OFFSET_NS),
    })
    .expect("ultrawide geometry")
}

pub fn full_4_3_rect() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    }
}

pub fn ultrawide_4_3_rect() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4000, 3000),
    }
}

pub fn frame_timing(exposure_start_ns: i64, readout_skew_ms: u64, rows: u32) -> FrameTiming {
    FrameTiming::new(FrameTimingParts {
        exposure_start: SensorTimestamp::from_nanos(exposure_start_ns),
        exposure: Duration::from_millis(6),
        readout_skew: Duration::from_millis(readout_skew_ms),
        rows,
    })
    .expect("timing")
}

pub fn stream(id: &str, epoch: u64) -> StreamKey {
    StreamKey {
        camera: CameraId::new(id).expect("camera id"),
        epoch: StreamEpoch(epoch),
    }
}

pub fn synthesize_gyro<F>(total_ns: i64, vel_fn: F) -> Vec<GyroSample>
where
    F: Fn(f64) -> [f64; 3],
{
    let count = (total_ns / GYRO_DT_NS) + 10;
    let mut out = Vec::with_capacity(count as usize);
    for i in -4..=count {
        let t_ns = i * GYRO_DT_NS;
        let t_s = (t_ns as f64) / 1e9;
        let [wx, wy, wz] = vel_fn(t_s);
        out.push(GyroSample {
            time: BoottimeNanos::from_nanos(t_ns),
            velocity: AngularVelocity {
                x_rad_per_s: wx as f32,
                y_rad_per_s: wy as f32,
                z_rad_per_s: wz as f32,
            },
        });
    }
    out
}

pub fn integrate_device_pose_at(samples: &[GyroSample], target_gyro_ns: f64) -> UnitQuat {
    let mut q = UnitQuat::IDENTITY;
    if samples.is_empty() {
        return q;
    }
    let start_ns = samples[0].time.as_nanos() as f64;
    if target_gyro_ns <= start_ns {
        return q;
    }
    for pair in samples.windows(2) {
        let t0 = pair[0].time.as_nanos() as f64;
        let t1 = pair[1].time.as_nanos() as f64;
        if t0 >= target_gyro_ns {
            break;
        }
        let end = t1.min(target_gyro_ns);
        let span = (t1 - t0).max(1.0);
        let frac = ((end - t0) / span).clamp(0.0, 1.0);
        let v0 = pair[0].velocity;
        let v1 = pair[1].velocity;
        let vx_end = f64::from(v0.x_rad_per_s) + frac * f64::from(v1.x_rad_per_s - v0.x_rad_per_s);
        let vy_end = f64::from(v0.y_rad_per_s) + frac * f64::from(v1.y_rad_per_s - v0.y_rad_per_s);
        let vz_end = f64::from(v0.z_rad_per_s) + frac * f64::from(v1.z_rad_per_s - v0.z_rad_per_s);
        let dt_s = (end - t0) / 1e9;
        let rot = [
            0.5 * (f64::from(v0.x_rad_per_s) + vx_end) * dt_s,
            0.5 * (f64::from(v0.y_rad_per_s) + vy_end) * dt_s,
            0.5 * (f64::from(v0.z_rad_per_s) + vz_end) * dt_s,
        ];
        q = q.then(UnitQuat::from_rotation_vector(rot));
    }
    q
}

pub fn assert_zero_black_pixels(grid: &WarpGrid, context: &str) {
    assert!(
        grid.all_vertices_within_unit_bounds(),
        "{context}: сетка вышла за пределы [0..1]²"
    );
}
