//! Синтетическая серия для тестов вида «Совмещение»: кадры одной сцены, сдвинутой на известные пиксели, с временем
//! экспозиции, перекосом затвора и показаниями гироскопа. Пишется настоящим `SeriesWriter` и читается тем же путём,
//! что серии с телефона.
//!
//! Размер кадра — наименьший, на котором сетка плиток и пирамида из настроек модуля по умолчанию не отказывают
//! (`FrameTooSmall`), поэтому он больше кадра остальных тестов стенда.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тестовая опора")]

use std::path::{Path, PathBuf};
use std::time::Duration;

use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::frame_passport::{
    CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, MissingCaptureMeta,
};
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::raw_format::RawFormat;
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use raw_series::{
    BufferLayout, ClosingFacts, EnvironmentFacts, FrameHeader, RecordingEnvironment, RegionRequest, RequestedSeries,
    SeriesId, SeriesLength, SeriesOrigin, SeriesStamp, SeriesStart, SeriesTermination, SeriesWriter,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};

use super::setup::{LoadedMotionProfile, load_motion_profile};
use crate::test_series::stream_passport_for;

/// Ширина кадра синтетической серии движения.
pub const WIDTH: u32 = 1536;
/// Высота кадра.
pub const HEIGHT: u32 = 1152;
/// Чёрный и белый сенсора тестовой серии (как в `test_series`).
const BLACK_CODE: f64 = 64.0;
const WHITE_CODE: f64 = 1023.0;
/// Шаг между кадрами, нс (60 к/с).
const FRAME_INTERVAL_NANOS: i64 = 16_666_667;
const FIRST_TIMESTAMP_NANOS: i64 = 5_000_000_000;
/// Выдержка и перекос затвора кадров.
const EXPOSURE: Duration = Duration::from_millis(8);
const READOUT_SKEW: Duration = Duration::from_millis(10);
/// Шаг показаний гироскопа, нс (400 Гц).
const GYRO_STEP_NANOS: i64 = 2_500_000;
/// Амплитуда шума кадра, коды RAW (равномерный, ±).
const NOISE_CODES: f64 = 2.0;

/// Профиль движения для тестов: камера «2» без стабилизации, ось в центре кадра.
pub const TEST_PROFILE_JSON: &str = r#"{
  "schema": "fasticamera.camera-motion/1",
  "device": "test-device",
  "cameras": [
    {
      "camera": "2",
      "facing": "back",
      "focal_px": 1200.0,
      "principal_point_px": [768.0, 576.0],
      "stabilization": "absent",
      "clock_offset_ns": 0,
      "source": "тест"
    }
  ]
}"#;

/// Что записать в гироскоп серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GyroRecording {
    /// Показаний нет совсем.
    None,
    /// Датчик покоя: нулевая угловая скорость на всём интервале (гироскоп ничего не предсказывает, кадры лежат
    /// на картинке сдвинуто: уточняет её картинка).
    Still,
}

/// Описание синтетической серии.
#[derive(Debug, Clone)]
pub struct MotionSeriesSpec {
    /// Смещение окна сцены каждого кадра, пиксели буфера. Точка кадра `p` показывает сцену в `p + смещение`, поэтому
    /// кадр `k` лёг на кадр `k − 1` со сдвигом `смещение[k] − смещение[k − 1]` (`map(p) = p + разность`).
    pub offsets: Vec<(i32, i32)>,
    /// Перекос затвора (`None` — паспорт кадра его не назвал).
    pub readout_skew: Option<Duration>,
    /// Гироскоп.
    pub gyro: GyroRecording,
    /// Номер кадра камеры, у которого нет метаданных (`None` — у всех есть).
    pub frame_without_metadata: Option<usize>,
    /// Перед областью «full» записать ещё вырезку «corner»: проверка, что прошлый кадр берётся по имени области, а не
    /// первой по порядку.
    pub crop_before_full: bool,
}

impl MotionSeriesSpec {
    /// Серия с перекосом затвора и нулевым гироскопом.
    pub fn with_offsets(offsets: &[(i32, i32)]) -> Self {
        Self {
            offsets: offsets.to_vec(),
            readout_skew: Some(READOUT_SKEW),
            gyro: GyroRecording::Still,
            frame_without_metadata: None,
            crop_before_full: false,
        }
    }
}

/// Профиль движения для тестов, разобранный тем же путём, что файл репозитория.
pub fn test_profile(root: &Path) -> LoadedMotionProfile {
    let path = root.join("camera-motion-test.json");
    std::fs::write(&path, TEST_PROFILE_JSON).unwrap();
    load_motion_profile(&path)
}

/// Профиль движения устройства из репозитория (для проверки, что он годится стенду).
pub fn repository_profile() -> LoadedMotionProfile {
    load_motion_profile(&crate::config::default_motion_profile_path())
}

/// Яркость сцены в долях белого в точке `(x, y)` (непрерывные координаты, гладкая, с контурами и пятнами).
pub fn scene_level(blobs: &[Blob], x: f64, y: f64) -> f64 {
    let mut value = 0.40;
    // Крупные детали (периоды в сотни пикселей, несоизмеримые между собой): у настоящих сцен они есть
    // всегда, и по ним совмещение на грубых уровнях пирамиды однозначно. Сцена из одних коротких волн
    // периодична, и на грубых уровнях сдвиг на период неотличим — плитки честно «расходятся».
    value += 0.10 * (x / 157.0 + 0.3).sin() * (y / 211.0 + 1.1).cos();
    value += 0.06 * ((x - 0.6 * y) / 97.0).sin();
    value += 0.12 * (x / 23.0 + 0.7).sin() * (y / 31.0).cos();
    value += 0.07 * ((x + 2.0 * y) / 11.0).sin();
    value += 0.05 * ((3.0 * x - y) / 7.3).cos();
    for blob in blobs {
        let squared = (x - blob.x).powi(2) + (y - blob.y).powi(2);
        // Дальше четырёх сигм пятно не вносит заметного: экономим время синтеза кадра.
        if squared > 16.0 * blob.sigma * blob.sigma {
            continue;
        }
        value += blob.amplitude * (-squared / (2.0 * blob.sigma * blob.sigma)).exp();
    }
    value.clamp(0.05, 0.95)
}

/// Пятно сцены.
#[derive(Debug, Clone, Copy)]
pub struct Blob {
    x: f64,
    y: f64,
    sigma: f64,
    amplitude: f64,
}

/// Пятна, разбросанные по сцене детерминированно (одна и та же сцена в каждом запуске).
pub fn make_blobs() -> Vec<Blob> {
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((state >> 33) as f64) / f64::from(1_u32 << 31)
    };
    (0..24)
        .map(|_| Blob {
            x: -200.0 + next() * (f64::from(WIDTH) + 400.0),
            y: -200.0 + next() * (f64::from(HEIGHT) + 400.0),
            sigma: 6.0 + next() * 22.0,
            amplitude: (next() - 0.5) * 0.5,
        })
        .collect()
}

/// Шум отсчёта: равномерный в `±NOISE_CODES`, зависит от кадра и места (кадры шумят по-разному).
fn noise(frame: usize, x: u32, y: u32) -> f64 {
    let mut hash = (frame as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(x).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ u64::from(y).wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^= hash >> 31;
    hash = hash.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    hash ^= hash >> 29;
    ((hash >> 11) as f64 / (1_u64 << 53) as f64 - 0.5) * 2.0 * NOISE_CODES
}

/// Байты RAW10 кадра `frame` со смещением окна сцены `offset`.
pub fn frame_bytes(blobs: &[Blob], frame: usize, offset: (i32, i32)) -> Vec<u8> {
    let span = WHITE_CODE - BLACK_CODE;
    let mut bytes = Vec::with_capacity((WIDTH / 4 * 5 * HEIGHT) as usize);
    for y in 0..HEIGHT {
        for group in 0..WIDTH / 4 {
            let mut codes = [0_u16; 4];
            for (lane, code) in codes.iter_mut().enumerate() {
                let x = group * 4 + lane as u32;
                let level = scene_level(
                    blobs,
                    f64::from(x) + f64::from(offset.0),
                    f64::from(y) + f64::from(offset.1),
                );
                let value = BLACK_CODE + level * span + noise(frame, x, y);
                *code = value.round().clamp(0.0, 1023.0) as u16;
            }
            bytes.extend(codes.iter().map(|code| (code >> 2) as u8));
            bytes.push(
                codes
                    .iter()
                    .enumerate()
                    .fold(0_u8, |acc, (lane, code)| acc | (((code & 0b11) as u8) << (2 * lane))),
            );
        }
    }
    bytes
}

fn timestamp_of(frame: usize) -> SensorTimestamp {
    SensorTimestamp::from_nanos(FIRST_TIMESTAMP_NANOS + FRAME_INTERVAL_NANOS * frame as i64)
}

fn header_for(frame: usize, spec: &MotionSeriesSpec) -> FrameHeader {
    let capture = if spec.frame_without_metadata == Some(frame) {
        FrameCaptureMeta::Missing {
            reason: MissingCaptureMeta::PairingTimedOut,
        }
    } else {
        FrameCaptureMeta::Paired(FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(100 + frame as i64),
                sensor_timestamp: Some(timestamp_of(frame)),
                exposure_time: Some(EXPOSURE),
                sensitivity_iso: Some(100),
                reported_frame_duration: None,
                rolling_shutter_skew: spec.readout_skew,
                three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
            },
            color: CaptureColorHints::default(),
        })
    };
    FrameHeader {
        sequence: FrameSequence(frame as u64),
        sensor_timestamp: timestamp_of(frame),
        capture,
    }
}

fn facts() -> EnvironmentFacts {
    EnvironmentFacts {
        thermal: None,
        free_space_bytes: Some(10_000_000_000),
    }
}

/// Пишет серию в `root/<id>` и отдаёт её каталог.
pub fn write_motion_series(root: &Path, id: &str, spec: &MotionSeriesSpec) -> PathBuf {
    let directory = root.join(id);
    let stride = WIDTH / 4 * 5;
    let frame_count = spec.offsets.len();
    let start = SeriesStart {
        series_id: SeriesId(id.to_owned()),
        origin: SeriesOrigin::Scenario {
            name: "isp-lab-motion-test".to_owned(),
        },
        requested: RequestedSeries {
            length: SeriesLength::Frames {
                count: frame_count as u32,
            },
            regions: if spec.crop_before_full {
                vec![
                    RegionRequest::crop(
                        "corner",
                        PixelRect {
                            left: 0,
                            top: 0,
                            size: PixelSize::new(64, 64),
                        },
                    ),
                    RegionRequest::whole_buffer("full"),
                ]
            } else {
                vec![RegionRequest::whole_buffer("full")]
            },
        },
        environment: RecordingEnvironment {
            app_build: "isp-lab-test".to_owned(),
            device: crate::test_series::TEST_DEVICE.to_owned(),
        },
        stream: stream_passport_for(PixelSize::new(WIDTH, HEIGHT)),
        buffer: BufferLayout {
            format: RawFormat::Raw10,
            width: WIDTH,
            height: HEIGHT,
            row_stride_bytes: stride,
            buffer_bytes: u64::from(stride) * u64::from(HEIGHT),
        },
        started: SeriesStamp {
            boottime: BoottimeNanos::from_nanos(FIRST_TIMESTAMP_NANOS - 1_000_000),
            wall_clock_millis: 1_800_000_000_000,
        },
        start_facts: facts(),
    };
    let mut writer = SeriesWriter::create(&directory, start).unwrap();
    let blobs = make_blobs();
    for (frame, offset) in spec.offsets.iter().enumerate() {
        writer
            .write_frame(header_for(frame, spec), &frame_bytes(&blobs, frame, *offset))
            .unwrap();
    }
    if spec.gyro == GyroRecording::Still {
        // С запасом до первого кадра и после последнего: модуль берёт показания вокруг интервала с полями.
        let first = FIRST_TIMESTAMP_NANOS - 100_000_000;
        let last = FIRST_TIMESTAMP_NANOS + FRAME_INTERVAL_NANOS * frame_count as i64 + 100_000_000;
        let samples: Vec<GyroSample> = (0..)
            .map(|step| first + step * GYRO_STEP_NANOS)
            .take_while(|time| *time <= last)
            .map(|time| GyroSample {
                time: BoottimeNanos::from_nanos(time),
                velocity: AngularVelocity {
                    x_rad_per_s: 0.0,
                    y_rad_per_s: 0.0,
                    z_rad_per_s: 0.0,
                },
            })
            .collect();
        writer.append_gyro(&samples).unwrap();
    }
    writer
        .finish(ClosingFacts {
            termination: SeriesTermination::ReachedRequestedLength,
            end_facts: facts(),
            reader_pool_exhaustions: 0,
            camera_lost_frames: raw_series::CameraLostFrames::Counted(0),
        })
        .unwrap();
    directory
}
