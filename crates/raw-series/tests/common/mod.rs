//! Общие заготовки тестов серии: маленький поток, детерминированные буферы, временный каталог.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{
    CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, MissingCaptureMeta, StreamPassport,
};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::lens_shading::{
    LensShadingCalibration, LensShadingCalibrationState, LensShadingGainGrid, NotCalibratedReason, ValidAreaOnSensor,
};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use raw_series::{
    BufferLayout, EnvironmentFacts, FrameHeader, RecordingEnvironment, RegionRequest, RequestedSeries, SeriesId,
    SeriesLength, SeriesOrigin, SeriesStamp, SeriesStart, ThermalFacts,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::{AngularVelocity, GyroSample};

/// Временный каталог теста: удаляется при выходе из теста.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("raw-series-test-{}-{label}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).expect("создать временный каталог");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Каталог серии внутри (ещё не создан: его создаёт писатель).
    pub fn series_dir(&self) -> PathBuf {
        self.0.join("series")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // Удаление — уборка после теста; ошибка здесь не влияет на результат проверки.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub const WIDTH: u32 = 16;
pub const HEIGHT: u32 = 8;
/// 16 px RAW10 = 20 байт, плюс 4 байта хвоста строки: stride отличается от плотной строки.
pub const STRIDE: u32 = 24;

pub fn layout() -> BufferLayout {
    BufferLayout {
        format: RawFormat::Raw10,
        width: WIDTH,
        height: HEIGHT,
        row_stride_bytes: STRIDE,
        buffer_bytes: u64::from(STRIDE) * u64::from(HEIGHT),
    }
}

/// Калибровка виньетирования 2×2 с «неудобными» float: проверяет точный круг записи.
pub fn calibrated_lens_shading() -> LensShadingCalibrationState {
    let grid = LensShadingGainGrid::new(
        2,
        2,
        vec![
            [1.0, 1.0, 1.0, 1.0],
            [1.234_567_9, 1.1, 1.1, 1.3],
            [1.5, 1.4000001, 1.4, 1.7],
            [std::f32::consts::E, 2.0, 2.0, std::f32::consts::PI],
        ],
    )
    .expect("сетка");
    LensShadingCalibrationState::Calibrated(Arc::new(LensShadingCalibration {
        camera: camera_id("2"),
        active_array: PixelSize::new(WIDTH, HEIGHT),
        grid,
    }))
}

pub fn not_calibrated() -> LensShadingCalibrationState {
    LensShadingCalibrationState::NotCalibrated(NotCalibratedReason::NoCalibrationForCamera)
}

pub fn stream_passport(lens_shading: LensShadingCalibrationState) -> Arc<StreamPassport> {
    let size = PixelSize::new(WIDTH, HEIGHT);
    Arc::new(StreamPassport {
        camera: camera_id("2"),
        raw_format: RawFormat::Raw10,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: ValidAreaOnSensor::whole_active_array(size),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Rggb,
        },
        static_levels: SensorLevels {
            black_level_pattern: [64; 4],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        lens_shading,
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).expect("60 к/с"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    })
}

/// Базовое время первого кадра и шаг 60 к/с.
pub const FIRST_TIMESTAMP_NANOS: i64 = 5_000_000_000;
pub const FRAME_INTERVAL_NANOS: i64 = 16_666_667;

pub fn timestamp_of(frame: u64) -> SensorTimestamp {
    SensorTimestamp::from_nanos(FIRST_TIMESTAMP_NANOS + FRAME_INTERVAL_NANOS * frame as i64)
}

/// Заголовок кадра: чётные кадры с парой (с «неудобными» значениями), нечётные — `Missing`.
pub fn header_for(sequence: u64) -> FrameHeader {
    let capture = if sequence.is_multiple_of(2) {
        FrameCaptureMeta::Paired(FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(100 + sequence as i64),
                sensor_timestamp: Some(timestamp_of(sequence)),
                exposure_time: Some(Duration::from_nanos(8_333_333)),
                sensitivity_iso: Some(400),
                reported_frame_duration: None,
                rolling_shutter_skew: Some(Duration::from_micros(13_660)),
                three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
            },
            color: CaptureColorHints::default(),
        })
    } else {
        FrameCaptureMeta::Missing {
            reason: MissingCaptureMeta::PairingTimedOut,
        }
    };
    FrameHeader {
        sequence: FrameSequence(sequence),
        sensor_timestamp: timestamp_of(sequence),
        capture,
    }
}

/// Детерминированный буфер кадра: каждый байт зависит от кадра и позиции (в том числе хвост строки).
pub fn buffer_for(frame: u64) -> Vec<u8> {
    (0..layout().buffer_bytes)
        .map(|position| {
            (position as u8)
                .wrapping_mul(31)
                .wrapping_add((frame as u8).wrapping_mul(7))
                .wrapping_add(1)
        })
        .collect()
}

pub fn crop_rect() -> PixelRect {
    PixelRect {
        left: 4,
        top: 2,
        size: PixelSize::new(8, 4),
    }
}

/// Ожидаемые байты вырезки, выбранные независимо от кода крейта: по строкам, 5 байт на 4 пикселя.
pub fn expected_crop_bytes(buffer: &[u8]) -> Vec<u8> {
    let mut expected = Vec::new();
    for row in 2..6usize {
        let row_start = row * STRIDE as usize;
        let from = row_start + 5; // left = 4 px → 5 байт
        expected.extend_from_slice(&buffer[from..from + 10]); // 8 px → 10 байт
    }
    expected
}

pub fn start_with(stream: Arc<StreamPassport>, regions: Vec<RegionRequest>, series_id: &str) -> SeriesStart {
    SeriesStart {
        series_id: SeriesId(series_id.to_owned()),
        origin: SeriesOrigin::Scenario {
            name: "test".to_owned(),
        },
        requested: RequestedSeries {
            length: SeriesLength::Frames { count: 3 },
            regions,
        },
        environment: RecordingEnvironment {
            app_build: "test-build 0.1.0".to_owned(),
            device: "test-device".to_owned(),
        },
        stream,
        buffer: layout(),
        started: SeriesStamp {
            boottime: BoottimeNanos::from_nanos(FIRST_TIMESTAMP_NANOS - 1_000_000),
            wall_clock_millis: 1_800_000_000_000,
        },
        start_facts: facts(),
    }
}

/// Обычный старт: весь кадр и вырезка.
pub fn default_start(series_id: &str) -> SeriesStart {
    start_with(
        stream_passport(not_calibrated()),
        vec![
            RegionRequest::whole_buffer("full"),
            RegionRequest::crop("center", crop_rect()),
        ],
        series_id,
    )
}

pub fn facts() -> EnvironmentFacts {
    EnvironmentFacts {
        thermal: Some(ThermalFacts {
            status: "none".to_owned(),
            headroom: Some(0.5),
        }),
        free_space_bytes: Some(10_000_000_000),
    }
}

pub fn gyro_sample(time_nanos: i64) -> GyroSample {
    GyroSample {
        time: BoottimeNanos::from_nanos(time_nanos),
        velocity: AngularVelocity {
            x_rad_per_s: 0.001 * (time_nanos % 1000) as f32,
            y_rad_per_s: -0.25,
            z_rad_per_s: 3.0e-5,
        },
    }
}

/// Показания гироскопа 400 Гц на отрезке `[from_nanos, to_nanos]` с шагом 2,5 мс.
pub fn gyro_stream(from_nanos: i64, to_nanos: i64) -> Vec<GyroSample> {
    (from_nanos..=to_nanos).step_by(2_500_000).map(gyro_sample).collect()
}
