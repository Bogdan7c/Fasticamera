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
use shell_contract::gravity::{GravitySample, GravityVector};
use shell_contract::motion::{AngularVelocity, GyroSample};
use video_stabilization::rotation::UnitQuat;
use video_stabilization::{FrameStabilizationInput, StabilizedFrame, VideoStabilizer, WarpGrid, device_quat_to_camera};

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

/// Съёмка одной камерой с заданным движением корпуса: выдаёт входы кадров, показания гравитации и
/// измеряет наклон горизонта в готовом кадре независимо от отчёта стабилизатора.
pub struct HandheldShot<'a> {
    /// Показания гироскопа всей съёмки.
    pub gyro: &'a [GyroSample],
    /// Геометрия камеры.
    pub geometry: CameraGeometry,
    /// Размер выходного кадра.
    pub output_extent: PixelSize,
    /// Направление «вверх» в осях устройства в момент начала съёмки (единичный вектор).
    pub initial_up_in_device: [f64; 3],
}

impl HandheldShot<'_> {
    /// Момент середины экспозиции центра кадра `frame_id` в часах гироскопа, нс.
    pub fn center_ns(&self, frame_id: u64) -> f64 {
        self.timing(frame_id)
            .center_mid_exposure_nanos(self.geometry.clock_offset())
    }

    /// Тайминг кадра без перекоса затвора: тесты горизонта меряют крен, а не rolling shutter.
    pub fn timing(&self, frame_id: u64) -> FrameTiming {
        frame_timing((frame_id as i64) * FRAME_DT_NS + 30_000_000, 0, 3072)
    }

    /// Вход стабилизатора для кадра `frame_id`.
    pub fn input(&self, frame_id: u64) -> FrameStabilizationInput {
        FrameStabilizationInput {
            frame_id,
            stream: stream("2", 1),
            geometry: self.geometry,
            valid_area: full_4_3_rect(),
            output_extent: self.output_extent,
            timing: self.timing(frame_id),
            image_alignment: None,
            user_zoom_crop: None,
            lens_facing: None,
        }
    }

    /// Показание датчика гравитации в момент кадра `frame_id` (вертикаль повёрнута вместе с корпусом).
    pub fn gravity(&self, frame_id: u64) -> GravitySample {
        let center_ns = self.center_ns(frame_id);
        let up = integrate_device_pose_at(self.gyro, center_ns)
            .inverse()
            .rotate_vec(self.initial_up_in_device);
        GravitySample {
            time: BoottimeNanos::from_nanos(center_ns.round() as i64),
            vector: GravityVector {
                x: (9.81 * up[0]) as f32,
                y: (9.81 * up[1]) as f32,
                z: (9.81 * up[2]) as f32,
            },
        }
    }

    /// Наклон горизонтали готового кадра относительно настоящего горизонта, градусы со знаком.
    ///
    /// Берутся две точки на средней линии кадра, переводятся лучами в мир через фактическую позу корпуса,
    /// и меряется угол между соединяющим их отрезком и горизонтальной плоскостью мира.
    pub fn file_horizon_tilt_deg(&self, frame: &StabilizedFrame) -> f64 {
        let axes = self.geometry.gyro_axes();
        let pose = device_quat_to_camera(
            integrate_device_pose_at(self.gyro, self.center_ns(frame.frame_id)),
            axes,
        );
        let focal = self.geometry.focal_px();
        let principal = self.geometry.principal_point();
        let world_ray = |u_out: f64| {
            let px = frame.warp_grid.map_output_uv_to_buffer_px(u_out, 0.5);
            pose.rotate_vec([(px.x - principal.x) / focal, (px.y - principal.y) / focal, 1.0])
        };
        let (left, right) = (world_ray(0.2), world_ray(0.8));
        let along = [right[0] - left[0], right[1] - left[1], right[2] - left[2]];
        let length = (along[0] * along[0] + along[1] * along[1] + along[2] * along[2]).sqrt();
        let up = axes.to_camera(self.initial_up_in_device);
        ((along[0] * up[0] + along[1] * up[1] + along[2] * up[2]) / length)
            .clamp(-1.0, 1.0)
            .asin()
            .to_degrees()
    }
}

/// Угол, на который горизонталь готового кадра повёрнута в сыром буфере, радианы: положительный — по
/// часовой стрелке для смотрящего на буфер (от `+x` к `+y`).
pub fn frame_rotation_in_buffer_rad(grid: &WarpGrid) -> f64 {
    let left = grid.map_output_uv_to_buffer_px(0.2, 0.5);
    let right = grid.map_output_uv_to_buffer_px(0.8, 0.5);
    (right.y - left.y).atan2(right.x - left.x)
}

/// Подача гироскопа стабилизатору «по кадру», как в продукте: перед каждым кадром отдаются все ещё не
/// отданные отсчёты до заданной «высокой воды». Интегратор хранит не больше `1500` отсчётов (`3.75 с`), поэтому
/// длинную съёмку одним куском подавать нельзя.
pub struct GyroFeeder<'a> {
    samples: &'a [GyroSample],
    next: usize,
}

impl<'a> GyroFeeder<'a> {
    /// Подача с первого отсчёта.
    pub fn new(samples: &'a [GyroSample]) -> Self {
        Self { samples, next: 0 }
    }

    /// Подача с первого отсчёта не раньше `from_ns` (всё более раннее считается уже ушедшим из журнала).
    pub fn starting_at(samples: &'a [GyroSample], from_ns: i64) -> Self {
        let next = samples.partition_point(|sample| sample.time.as_nanos() < from_ns);
        Self { samples, next }
    }

    /// Отдаёт стабилизатору все неотданные отсчёты со временем не позже `high_water_ns`.
    pub fn feed_until(&mut self, stabilizer: &mut VideoStabilizer, high_water_ns: i64) {
        let end =
            self.next + self.samples[self.next..].partition_point(|sample| sample.time.as_nanos() <= high_water_ns);
        stabilizer.ingest_gyro_samples(&self.samples[self.next..end]);
        self.next = end;
    }
}

impl HandheldShot<'_> {
    /// Вход стабилизатора для кадра `frame_id` с заданным перекосом затвора (мс на всю высоту кадра).
    pub fn input_with_readout(&self, frame_id: u64, readout_skew_ms: u64) -> FrameStabilizationInput {
        FrameStabilizationInput {
            timing: frame_timing((frame_id as i64) * FRAME_DT_NS + 30_000_000, readout_skew_ms, 3072),
            ..self.input(frame_id)
        }
    }

    /// «Высокая вода» подачи гироскопа для кадра, как в продукте: середина экспозиции последней строки
    /// плюс `40 мс` запаса, нс.
    pub fn gyro_high_water_ns(&self, frame_id: u64, readout_skew_ms: u64) -> i64 {
        let input = self.input_with_readout(frame_id, readout_skew_ms);
        let last_row = input.timing.rows().saturating_sub(1);
        let last_row_mid = input
            .timing
            .row_mid_exposure_nanos(f64::from(last_row), self.geometry.clock_offset());
        last_row_mid.round() as i64 + 40_000_000
    }
}
