//! Синтетическая «ручная» съёмка для тестов повтора: движение корпуса, время кадров, гравитация.
//!
//! Тестовая заготовка этого crate-а: помощники из тестов `video-stabilization` нельзя импортировать из
//! другого crate-а, а размер нужного кода мал.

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
use video_stabilization::FrameStabilizationInput;
use video_stabilization::rotation::UnitQuat;

/// Период кадра при `60` кадр/с, нс.
pub const FRAME_DT_NS: i64 = 16_666_667;
/// Период отсчёта гироскопа `400` Гц, нс.
pub const GYRO_DT_NS: i64 = 2_500_000;
/// Поправка часов гироскопа, нс.
pub const CLOCK_OFFSET_NS: i64 = 3_000_000;
/// Перекос затвора, мс: rolling shutter входит в сетку.
pub const READOUT_SKEW_MS: u64 = 8;
/// Выдержка кадра, мс.
pub const EXPOSURE_MS: u64 = 6;
/// Строк в кадре.
pub const ROWS: u32 = 3072;
/// Размер выходного кадра.
pub const OUTPUT_EXTENT: (u32, u32) = (3840, 2160);
/// Полезная область буфера камеры `[x, y, w, h]`.
pub const VALID_AREA: [u32; 4] = [0, 0, 4096, 3072];
/// Поле обработки, как в `4K`: очищенный прямоугольник `4096 × 2736`.
pub const SOURCE_RECT: [u32; 4] = [0, 0, 4096, 2736];
/// Номер камеры в ключе потока.
pub const CAMERA_ID: &str = "2";
/// Поколение потока.
pub const STREAM_EPOCH: u64 = 1;

/// Отсчёты гироскопа с заданной угловой скоростью (рад/с по осям устройства) на `total_ns` нс.
pub fn synthesize_gyro(total_ns: i64, velocity_at: impl Fn(f64) -> [f64; 3]) -> Vec<GyroSample> {
    let count = total_ns / GYRO_DT_NS + 10;
    (-4..=count)
        .map(|index| {
            let time_ns = index * GYRO_DT_NS;
            let [x, y, z] = velocity_at(time_ns as f64 / 1e9);
            GyroSample {
                time: BoottimeNanos::from_nanos(time_ns),
                velocity: AngularVelocity {
                    x_rad_per_s: x as f32,
                    y_rad_per_s: y as f32,
                    z_rad_per_s: z as f32,
                },
            }
        })
        .collect()
}

/// «Ручная» съёмка с упорами: дрожь рук `~0,7°` на `4–6 Гц` и резкие рывки на `40°` за `0,1 с` (в `1,0; 3,4;
/// 6,8; 8,5 с) с неподвижностью между ними. Рывок выводит поправку за запас сенсора, ограничитель набирает
/// смещение, а на неподвижной руке оно не возвращается к центру — это долгая память стабилизатора.
pub fn handheld_with_flicks() -> Vec<GyroSample> {
    let flick_rate = 40.0_f64.to_radians() / 0.1;
    let jitter = 0.7_f64.to_radians();
    let (fx, fy) = (std::f64::consts::TAU * 6.0, std::f64::consts::TAU * 4.3);
    let flicks = [(1.0, 1.0), (3.4, -1.0), (6.8, 1.0), (8.5, -1.0)];
    synthesize_gyro(10_500_000_000, |t_s| {
        let in_flick = flicks.iter().find(|(start, _)| (*start..*start + 0.1).contains(&t_s));
        let (flick_x, flick_y) = in_flick.map_or((0.0, 0.0), |(_, sign)| (sign * flick_rate, sign * 0.7 * flick_rate));
        [
            jitter * fx * (fx * t_s).cos() + flick_x,
            jitter * fy * (fy * t_s).cos() + flick_y,
            0.0,
        ]
    })
}

/// Геометрия основной камеры без оптической стабилизации.
pub fn main_camera_geometry() -> CameraGeometry {
    CameraGeometry::new(CameraGeometrySpec {
        focal_px: 2865.85,
        principal_point: BufferPoint::new(2040.3, 1515.4),
        gyro_axes: GyroAxes::derived(SensorOrientation::Degrees90, LensFacing::Back),
        stabilization: OpticalStabilization::Absent,
        clock_offset: ClockOffset::from_nanos(CLOCK_OFFSET_NS),
    })
    .expect("геометрия основной камеры")
}

/// Поза корпуса в момент `target_gyro_ns` по тем же отсчётам (независимое от стабилизатора интегрирование).
fn integrate_device_pose_at(samples: &[GyroSample], target_gyro_ns: f64) -> UnitQuat {
    let mut pose = UnitQuat::IDENTITY;
    for pair in samples.windows(2) {
        let (t0, t1) = (pair[0].time.as_nanos() as f64, pair[1].time.as_nanos() as f64);
        if t0 >= target_gyro_ns {
            break;
        }
        let end = t1.min(target_gyro_ns);
        let fraction = ((end - t0) / (t1 - t0).max(1.0)).clamp(0.0, 1.0);
        let (v0, v1) = (pair[0].velocity, pair[1].velocity);
        let lerp = |a: f32, b: f32| f64::from(a) + fraction * f64::from(b - a);
        let dt_s = (end - t0) / 1e9;
        pose = pose.then(UnitQuat::from_rotation_vector([
            0.5 * (f64::from(v0.x_rad_per_s) + lerp(v0.x_rad_per_s, v1.x_rad_per_s)) * dt_s,
            0.5 * (f64::from(v0.y_rad_per_s) + lerp(v0.y_rad_per_s, v1.y_rad_per_s)) * dt_s,
            0.5 * (f64::from(v0.z_rad_per_s) + lerp(v0.z_rad_per_s, v1.z_rad_per_s)) * dt_s,
        ]));
    }
    pose
}

/// Съёмка одной камерой: входы кадров, гравитация и «высокая вода» подачи гироскопа.
pub struct Shot<'a> {
    pub gyro: &'a [GyroSample],
    pub geometry: CameraGeometry,
    /// Направление «вверх» в осях устройства в начале съёмки.
    pub initial_up_in_device: [f64; 3],
}

impl Shot<'_> {
    /// Время кадра `frame_id`.
    pub fn timing(&self, frame_id: u64) -> FrameTiming {
        FrameTiming::new(FrameTimingParts {
            exposure_start: SensorTimestamp::from_nanos(self.exposure_start_ns(frame_id)),
            exposure: Duration::from_millis(EXPOSURE_MS),
            readout_skew: Duration::from_millis(READOUT_SKEW_MS),
            rows: ROWS,
        })
        .expect("время кадра")
    }

    /// Начало экспозиции кадра, нс (оно же `sensor_ns` кадра).
    pub fn exposure_start_ns(&self, frame_id: u64) -> i64 {
        (frame_id as i64) * FRAME_DT_NS + 30_000_000
    }

    /// Вход стабилизатора для кадра.
    pub fn input(&self, frame_id: u64) -> FrameStabilizationInput {
        FrameStabilizationInput {
            frame_id,
            stream: StreamKey {
                camera: CameraId::new(CAMERA_ID).expect("камера"),
                epoch: StreamEpoch(STREAM_EPOCH),
            },
            geometry: self.geometry,
            valid_area: PixelRect {
                left: VALID_AREA[0],
                top: VALID_AREA[1],
                size: PixelSize::new(VALID_AREA[2], VALID_AREA[3]),
            },
            output_extent: PixelSize::new(OUTPUT_EXTENT.0, OUTPUT_EXTENT.1),
            timing: self.timing(frame_id),
            image_alignment: None,
            user_zoom_crop: None,
            lens_facing: Some(LensFacing::Back),
        }
    }

    /// Момент середины экспозиции центра кадра в часах гироскопа, нс.
    pub fn center_ns(&self, frame_id: u64) -> f64 {
        self.timing(frame_id)
            .center_mid_exposure_nanos(self.geometry.clock_offset())
    }

    /// Показание гравитации в момент кадра (вертикаль повёрнута вместе с корпусом).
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

    /// «Высокая вода» подачи гироскопа для кадра, как в продукте: середина экспозиции последней строки плюс
    /// `40 мс` запаса, нс.
    pub fn gyro_high_water_ns(&self, frame_id: u64) -> i64 {
        let timing = self.timing(frame_id);
        let last_row_mid = timing.row_mid_exposure_nanos(f64::from(timing.rows() - 1), self.geometry.clock_offset());
        last_row_mid.round() as i64 + 40_000_000
    }
}
