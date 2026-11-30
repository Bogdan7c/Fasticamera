//! Синтетические серии для проверки замера движения.
//!
//! Серии пишутся НАСТОЯЩИМ `raw_series::SeriesWriter` и читаются тем же путём, что и серии телефона.
//! Кадр строится так, как его видела бы камера: гладкая фактура мира, на которую смотрят через
//! поворот `K·R(φ)·K⁻¹`; гироскоп получает ту же угловую скорость с заложенным сдвигом часов.
//! Поворот задан в осях УСТРОЙСТВА и переводится в оси камеры тем же `GyroAxes::derived`, что у модуля
//! движения: так проверяется вся цепочка «серия → кадры → пары → отчёт», а соглашение осей — отдельными
//! тестами подгонки.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{
    CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, StreamPassport,
};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::LensFacing;
use camera_contract::lens_shading::{LensShadingCalibrationState, NotCalibratedReason, ValidAreaOnSensor};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use camera_motion::{DeviceMotionProfile, GyroAxes};
use noise_calibration::SeriesEntry;
use raw_series::{
    BufferLayout, ClosingFacts, EnvironmentFacts, FrameHeader, RecordingEnvironment, RegionRequest, RequestedSeries,
    SeriesId, SeriesLength, SeriesOrigin, SeriesStamp, SeriesStart, SeriesTermination, SeriesWriter, ThermalFacts,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};
use std::sync::Arc;

/// Размер буфера кадра в тестах (кратен 4: RAW10 упаковывает по 4 пикселя).
pub const WIDTH: u32 = 256;
pub const HEIGHT: u32 = 192;
/// Фокус в пикселях буфера (профиль и картинка согласованы).
pub const FOCAL_PX: f64 = 900.0;
pub const BLACK: f64 = 64.0;
/// Шаг кадров: 50 кадров в секунду.
pub const FRAME_PERIOD_NANOS: i64 = 20_000_000;
const EXPOSURE: Duration = Duration::from_millis(5);
const FIRST_FRAME_NANOS: i64 = 10_000_000_000;
const GYRO_PERIOD_NANOS: i64 = 2_500_000;

/// Временный каталог теста.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "motion-calibration-test-{}-{label}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("создать временный каталог");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // Уборка после теста; ошибка здесь не влияет на проверяемый результат.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Детерминированный ГПСЧ (xorshift64*) с гауссом по Боксу — Мюллеру.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn uniform(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    pub fn gauss(&mut self) -> f64 {
        let (u1, u2) = (self.uniform(), self.uniform());
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// Гладкая фактура мира: сумма синусоид с длинами волн 30–110 пикселей (мельче — совмещение на половинном разрешении alias-ит и смещает оценку).
pub struct Texture {
    waves: Vec<(f64, f64, f64, f64)>,
}

impl Texture {
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let waves = (0..14)
            .map(|_| {
                let wavelength = 30.0 + 80.0 * rng.uniform();
                let direction = 2.0 * std::f64::consts::PI * rng.uniform();
                let wave_number = 2.0 * std::f64::consts::PI / wavelength;
                (
                    wave_number * direction.cos(),
                    wave_number * direction.sin(),
                    2.0 * std::f64::consts::PI * rng.uniform(),
                    20.0 + 25.0 * rng.uniform(),
                )
            })
            .collect();
        Self { waves }
    }

    /// Яркость в точке мира (в DN над чёрным).
    pub fn at(&self, x: f64, y: f64) -> f64 {
        300.0
            + self
                .waves
                .iter()
                .map(|(kx, ky, phase, amplitude)| amplitude * (kx * x + ky * y + phase).sin())
                .sum::<f64>()
    }
}

/// Поворот устройства: углы по осям устройства как функция времени от начала серии (секунды), радианы.
#[derive(Clone, Copy)]
pub struct RotationProgram {
    /// Амплитуда по осям x и y, рад.
    pub amplitude_rad: [f64; 2],
    /// Частота, Гц.
    pub frequency_hz: f64,
}

impl RotationProgram {
    pub const STILL: Self = Self {
        amplitude_rad: [0.0, 0.0],
        frequency_hz: 1.0,
    };

    /// Угол по осям устройства `[x, y, z]` в момент `seconds`.
    pub fn angle(&self, seconds: f64) -> [f64; 3] {
        let omega = 2.0 * std::f64::consts::PI * self.frequency_hz;
        [
            self.amplitude_rad[0] * (omega * seconds).sin(),
            self.amplitude_rad[1] * (omega * seconds + 1.0).sin(),
            0.0,
        ]
    }

    /// Угловая скорость (производная угла), рад/с.
    pub fn velocity(&self, seconds: f64) -> [f64; 3] {
        let omega = 2.0 * std::f64::consts::PI * self.frequency_hz;
        [
            self.amplitude_rad[0] * omega * (omega * seconds).cos(),
            self.amplitude_rad[1] * omega * (omega * seconds + 1.0).cos(),
            0.0,
        ]
    }
}

/// Движущаяся заплатка: собственная фактура, едет по кадру независимо от камеры.
#[derive(Clone, Copy)]
pub struct MovingPatch {
    pub left: u32,
    pub top: u32,
    pub side: u32,
    /// Сдвиг заплатки за кадр, px.
    pub step_px: f64,
}

/// Описание синтетической серии.
#[derive(Clone)]
pub struct Scenario {
    pub series_id: String,
    pub scene: String,
    pub frames: usize,
    pub rotation: RotationProgram,
    /// На сколько метка гироскопа позже настоящего момента (заложенный сдвиг часов).
    pub gyro_clock_lag_nanos: i64,
    /// Во сколько раз картинка двигается меньше, чем говорит гироскоп (1 — стабилизации нет).
    pub image_motion_gain: f64,
    /// Время от начала экспозиции первой до «строки за последней».
    pub readout_skew: Duration,
    pub moving_patch: Option<MovingPatch>,
    /// После этого кадра (по номеру записи) сквозной номер перескакивает на столько кадров.
    pub recording_gap_after_frame: Option<(usize, u64)>,
    /// Какую ориентацию осей использовать при построении кадров (профиль всегда `Back`, 90°).
    pub facing_used_for_images: LensFacing,
    /// Писать вырезку вместо всего кадра (сторона, px).
    pub crop_side: Option<u32>,
    pub noise_sigma_dn: f64,
    /// Бочкообразная дисторсия объектива (0 — точечная камера).
    pub barrel_k: f64,
    /// Полезная область начинается не в углу буфера, а с отступом в столько пикселей с каждой стороны
    /// (0 — вся область буфера). Кадр по-прежнему строится в пикселях буфера.
    pub valid_area_inset: u32,
    pub seed: u64,
}

impl Scenario {
    pub fn new(series_id: &str, scene: &str) -> Self {
        Self {
            series_id: series_id.to_owned(),
            scene: scene.to_owned(),
            frames: 30,
            rotation: RotationProgram {
                amplitude_rad: [0.012, 0.010],
                frequency_hz: 5.0,
            },
            gyro_clock_lag_nanos: 0,
            image_motion_gain: 1.0,
            readout_skew: Duration::ZERO,
            moving_patch: None,
            recording_gap_after_frame: None,
            facing_used_for_images: LensFacing::Back,
            crop_side: None,
            noise_sigma_dn: 1.0,
            barrel_k: 0.0,
            valid_area_inset: 0,
            seed: 7,
        }
    }

    pub fn index_entry(&self) -> SeriesEntry {
        SeriesEntry {
            series_id: self.series_id.clone(),
            scene: self.scene.clone(),
            camera: "2".to_owned(),
            kind: "full_frame".to_owned(),
            iso: Some(100),
            exposure_ns: Some(5_000_000),
        }
    }
}

/// Профиль движения устройства для тестов: одна камера «2», фокус `FOCAL_PX`.
pub fn profile(stabilization: &str) -> DeviceMotionProfile {
    profile_with_axis(stabilization, [f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0])
}

/// То же с осью `axis` в пикселях активной области (у серии с отступом полезной области ось в активной
/// области — середина буфера минус отступ).
pub fn profile_with_axis(stabilization: &str, axis: [f64; 2]) -> DeviceMotionProfile {
    let text = format!(
        r#"{{"schema":"fasticamera.camera-motion/1","device":"test","cameras":[{{"camera":"2","facing":"back",
        "focal_px":{FOCAL_PX},"principal_point_px":[{},{}],"stabilization":"{stabilization}",
        "clock_offset_ns":0,"source":"тест"}}]}}"#,
        axis[0], axis[1]
    );
    DeviceMotionProfile::parse(&text).expect("профиль теста")
}

fn rodrigues(vector: [f64; 3]) -> [[f64; 3]; 3] {
    let angle = vector[0].hypot(vector[1]).hypot(vector[2]);
    if angle < 1e-15 {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let axis = vector.map(|component| component / angle);
    let (sin, cos) = angle.sin_cos();
    let skew = [
        [0.0, -axis[2], axis[1]],
        [axis[2], 0.0, -axis[0]],
        [-axis[1], axis[0], 0.0],
    ];
    let mut matrix = [[0.0; 3]; 3];
    for row in 0..3 {
        for column in 0..3 {
            let identity = if row == column { 1.0 } else { 0.0 };
            let skew_squared: f64 = (0..3).map(|k| skew[row][k] * skew[k][column]).sum();
            matrix[row][column] = identity + sin * skew[row][column] + (1.0 - cos) * skew_squared;
        }
    }
    matrix
}

type Matrix3 = [[f64; 3]; 3];

fn multiply(left: &Matrix3, right: &Matrix3) -> Matrix3 {
    let mut product = [[0.0; 3]; 3];
    for row in 0..3 {
        for column in 0..3 {
            product[row][column] = (0..3).map(|k| left[row][k] * right[k][column]).sum();
        }
    }
    product
}

/// Орбита камеры: ориентация «камера → мир» получается ИНТЕГРИРОВАНИЕМ угловой скорости в осях камеры
/// (`R ← R·exp(ω·dt)`), как её видит гироскоп; поворот вектором-суммой дал бы вторую степень ошибки
/// (повороты вокруг разных осей не коммутируют) и выдал бы её за ошибку замера.
struct Trajectory {
    scenario: Scenario,
    checkpoints: Vec<Matrix3>,
}

/// Шаг контрольных точек орбиты, секунды.
const TRAJECTORY_STEP: f64 = 0.000_25;

impl Trajectory {
    fn new(scenario: &Scenario) -> Self {
        let total_seconds = scenario.frames as f64 * (FRAME_PERIOD_NANOS as f64) * 1e-9 + 0.1;
        let steps = (total_seconds / TRAJECTORY_STEP).ceil() as usize;
        let mut checkpoints = Vec::with_capacity(steps + 1);
        let mut orientation = rodrigues([0.0; 3]);
        checkpoints.push(orientation);
        for step in 0..steps {
            let middle = (step as f64 + 0.5) * TRAJECTORY_STEP;
            let omega = camera_velocity(scenario, middle).map(|value| value * TRAJECTORY_STEP);
            orientation = multiply(&orientation, &rodrigues(omega));
            checkpoints.push(orientation);
        }
        Self {
            scenario: scenario.clone(),
            checkpoints,
        }
    }

    /// Ориентация камеры в момент `seconds` от начала серии.
    fn orientation_at(&self, seconds: f64) -> Matrix3 {
        let position = (seconds / TRAJECTORY_STEP).floor().max(0.0) as usize;
        let index = position.min(self.checkpoints.len() - 1);
        let remainder = seconds - index as f64 * TRAJECTORY_STEP;
        let omega = camera_velocity(&self.scenario, seconds).map(|value| value * remainder);
        multiply(&self.checkpoints[index], &rodrigues(omega))
    }
}

/// Куда в мире смотрит пиксель `(x, y)` при ориентации камеры `matrix`: `K·R·K⁻¹·p`.
fn world_point(matrix: &Matrix3, x: f64, y: f64, barrel_k: f64) -> (f64, f64) {
    let (cx, cy) = (f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);
    let (dx, dy) = ((x - cx) / FOCAL_PX, (y - cy) / FOCAL_PX);
    // Бочка: пиксель дальше от оси смотрит на больший угол, чем в точечной модели (u = d·(1 + k·|d|²)).
    let stretch = 1.0 + barrel_k * (dx * dx + dy * dy);
    let ray = [dx * stretch, dy * stretch, 1.0];
    let rotated: Vec<f64> = (0..3)
        .map(|row| (0..3).map(|k| matrix[row][k] * ray[k]).sum())
        .collect();
    (
        FOCAL_PX * rotated[0] / rotated[2] + cx,
        FOCAL_PX * rotated[1] / rotated[2] + cy,
    )
}

/// Угловая скорость камеры (оси камеры) в момент `seconds`, с учётом доли движения, которую оставила стабилизация.
fn camera_velocity(scenario: &Scenario, seconds: f64) -> [f64; 3] {
    let axes = GyroAxes::derived(SensorOrientation::Degrees90, scenario.facing_used_for_images);
    axes.to_camera(scenario.rotation.velocity(seconds))
        .map(|velocity| velocity * scenario.image_motion_gain)
}

fn stream_passport(valid_area_inset: u32) -> Arc<StreamPassport> {
    let size = PixelSize::new(WIDTH, HEIGHT);
    let valid_size = PixelSize::new(WIDTH - 2 * valid_area_inset, HEIGHT - 2 * valid_area_inset);
    Arc::new(StreamPassport {
        camera: camera_id("2"),
        raw_format: RawFormat::Raw10,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect {
            left: valid_area_inset,
            top: valid_area_inset,
            size: valid_size,
        },
        // Активная область сенсора = полезная область (масштаб 1): ось профиля отсчитана от её угла.
        sensor_area: ValidAreaOnSensor::whole_active_array(valid_size),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [BLACK as u32; 4],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        lens_shading: LensShadingCalibrationState::NotCalibrated(NotCalibratedReason::NoCalibrationForCamera),
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(50).expect("50 к/с"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    })
}

/// Упаковка плотной плоскости отсчётов в RAW10 (шаг строки — полезные байты).
fn pack_raw10(samples: &[u16], width: usize) -> Vec<u8> {
    let rows = samples.len() / width;
    let row_bytes = width / 4 * 5;
    let mut bytes = vec![0u8; row_bytes * rows];
    for row in 0..rows {
        for group in 0..width / 4 {
            let base = row * row_bytes + group * 5;
            let mut low_bits = 0u8;
            for pixel in 0..4 {
                let value = samples[row * width + group * 4 + pixel];
                bytes[base + pixel] = (value >> 2) as u8;
                low_bits |= ((value & 0b11) as u8) << (2 * pixel);
            }
            bytes[base + 4] = low_bits;
        }
    }
    bytes
}

/// Усиление канала по позиции в квадрате 2×2 (мозаика BGGR).
fn channel_gain(x: u32, y: u32) -> f64 {
    [0.6, 0.9, 0.9, 1.0][((y % 2) * 2 + (x % 2)) as usize]
}

/// Один кадр: мозаика всего буфера.
fn synthesize_frame(
    scenario: &Scenario,
    trajectory: &Trajectory,
    texture: &Texture,
    patch_texture: &Texture,
    frame: usize,
    rng: &mut Rng,
) -> Vec<u16> {
    let frame_start_seconds = (frame as f64) * (FRAME_PERIOD_NANOS as f64) * 1e-9;
    let exposure_half = EXPOSURE.as_secs_f64() / 2.0;
    let skew = scenario.readout_skew.as_secs_f64();
    let mut samples = vec![0u16; (WIDTH * HEIGHT) as usize];
    for y in 0..HEIGHT {
        // Своё время у каждой строки: перекос затвора.
        let row_seconds = frame_start_seconds + skew * f64::from(y) / f64::from(HEIGHT) + exposure_half;
        let orientation = trajectory.orientation_at(row_seconds);
        for x in 0..WIDTH {
            let (world_x, world_y) =
                world_point(&orientation, f64::from(x) + 0.5, f64::from(y) + 0.5, scenario.barrel_k);
            let mut signal = texture.at(world_x, world_y);
            if let Some(patch) = scenario.moving_patch
                && (patch.left..patch.left + patch.side).contains(&x)
                && (patch.top..patch.top + patch.side).contains(&y)
            {
                signal = patch_texture.at(f64::from(x) + patch.step_px * frame as f64, f64::from(y));
            }
            let value = BLACK + signal * channel_gain(x, y) + scenario.noise_sigma_dn * rng.gauss();
            samples[(y * WIDTH + x) as usize] = value.round().clamp(0.0, 1023.0) as u16;
        }
    }
    samples
}

fn facts() -> EnvironmentFacts {
    EnvironmentFacts {
        thermal: Some(ThermalFacts {
            status: "none".to_owned(),
            headroom: Some(0.5),
        }),
        free_space_bytes: Some(10_000_000_000),
    }
}

fn frame_header(scenario: &Scenario, frame: usize) -> FrameHeader {
    let mut sequence = frame as u64;
    if let Some((after, missing)) = scenario.recording_gap_after_frame
        && frame > after
    {
        sequence += missing;
    }
    let timestamp = SensorTimestamp::from_nanos(FIRST_FRAME_NANOS + FRAME_PERIOD_NANOS * frame as i64);
    FrameHeader {
        sequence: FrameSequence(sequence),
        sensor_timestamp: timestamp,
        capture: FrameCaptureMeta::Paired(FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(sequence as i64),
                sensor_timestamp: Some(timestamp),
                exposure_time: Some(EXPOSURE),
                sensitivity_iso: Some(100),
                reported_frame_duration: None,
                rolling_shutter_skew: Some(scenario.readout_skew),
                three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
            },
            color: CaptureColorHints {
                dynamic_black_level: Some([BLACK as f32; 4]),
                dynamic_white_level: Some(1023),
                ..CaptureColorHints::default()
            },
        }),
    }
}

/// Показания гироскопа: у метки `t` — скорость в настоящий момент `t − lag`.
fn gyro_samples(scenario: &Scenario) -> Vec<GyroSample> {
    let start = FIRST_FRAME_NANOS - 300_000_000;
    let end = FIRST_FRAME_NANOS + FRAME_PERIOD_NANOS * scenario.frames as i64 + 300_000_000;
    (0..)
        .map(|step| start + step * GYRO_PERIOD_NANOS)
        .take_while(|label| *label <= end)
        .map(|label| {
            let true_seconds = (label - scenario.gyro_clock_lag_nanos - FIRST_FRAME_NANOS) as f64 * 1e-9;
            let velocity = scenario.rotation.velocity(true_seconds);
            GyroSample {
                time: BoottimeNanos::from_nanos(label),
                velocity: AngularVelocity {
                    x_rad_per_s: velocity[0] as f32,
                    y_rad_per_s: velocity[1] as f32,
                    z_rad_per_s: velocity[2] as f32,
                },
            }
        })
        .collect()
}

/// Пишет серию в `root/<series_id>` настоящим писателем формата v1.
pub fn write_series(root: &Path, scenario: &Scenario) {
    let size = PixelSize::new(WIDTH, HEIGHT);
    let row_stride = WIDTH / 4 * 5;
    let crop = scenario.crop_side.map(|side| PixelRect {
        left: 32,
        top: 32,
        size: PixelSize::new(side, side),
    });
    let region = match crop {
        Some(rect) => RegionRequest::crop("center", rect),
        None => RegionRequest::whole_buffer("full"),
    };
    let start = SeriesStart {
        series_id: SeriesId(scenario.series_id.clone()),
        origin: SeriesOrigin::Scenario {
            name: "test".to_owned(),
        },
        requested: RequestedSeries {
            length: SeriesLength::Frames {
                count: scenario.frames as u32,
            },
            regions: vec![region],
        },
        environment: RecordingEnvironment {
            app_build: "test".to_owned(),
            device: "test".to_owned(),
        },
        stream: stream_passport(scenario.valid_area_inset),
        buffer: BufferLayout {
            format: RawFormat::Raw10,
            width: size.width,
            height: size.height,
            row_stride_bytes: row_stride,
            buffer_bytes: u64::from(row_stride) * u64::from(size.height),
        },
        started: SeriesStamp {
            boottime: BoottimeNanos::from_nanos(FIRST_FRAME_NANOS - 1_000_000_000),
            wall_clock_millis: 1_800_000_000_000,
        },
        start_facts: facts(),
    };
    let mut writer = SeriesWriter::create(&root.join(&scenario.series_id), start).expect("создать серию");
    writer.append_gyro(&gyro_samples(scenario)).expect("записать гироскоп");
    let texture = Texture::new(scenario.seed);
    let patch_texture = Texture::new(scenario.seed + 1000);
    let mut rng = Rng::new(scenario.seed + 1);
    let trajectory = Trajectory::new(scenario);
    for frame in 0..scenario.frames {
        let samples = synthesize_frame(scenario, &trajectory, &texture, &patch_texture, frame, &mut rng);
        // Буфер камеры — весь кадр; вырезку писатель берёт сам по запросу области.
        let bytes = pack_raw10(&samples, WIDTH as usize);
        writer
            .write_frame(frame_header(scenario, frame), &bytes)
            .expect("записать кадр");
    }
    writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: facts(),
            reader_pool_exhaustions: 0,
            camera_lost_frames: raw_series::CameraLostFrames::Counted(0),
        })
        .expect("закрыть серию");
}

/// Пишет серии и возвращает их строки индекса.
pub fn write_all(root: &Path, scenarios: &[Scenario]) -> Vec<SeriesEntry> {
    scenarios
        .iter()
        .map(|scenario| {
            write_series(root, scenario);
            scenario.index_entry()
        })
        .collect()
}

/// Настройки замера под малый кадр: пирамида из четырёх уровней и сетка 3×2 помещаются в 256×192.
pub fn small_frame_settings() -> motion_calibration::MeasureSettings {
    let mut settings = motion_calibration::MeasureSettings::default();
    settings.motion.image.levels = 4;
    settings.motion.image.tile_columns = 3;
    settings.motion.image.tile_rows = 2;
    settings
}

/// То же, но сетка 4×3: с шестью плитками подгонка (восемь параметров) успевает «объяснить» заплатку,
/// а выброс можно назвать выбросом, только когда согласных плиток заметно больше параметров.
pub fn many_tiles_settings() -> motion_calibration::MeasureSettings {
    let mut settings = small_frame_settings();
    settings.motion.image.levels = 3;
    settings.motion.image.tile_columns = 4;
    settings.motion.image.tile_rows = 3;
    settings
}
