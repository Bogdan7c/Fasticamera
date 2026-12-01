//! Синтетическая серия для тестов ядра: маленькие кадры RAW10 основной камеры, белое в подсказках, кадр без
//! метаданных и названный пропуск записи. Пишется настоящим `SeriesWriter` во временный каталог, читается тем
//! же путём, что серии с телефона.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тестовая опора")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::capabilities::{LensShading, RawSupport, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::{camera_id, main_wide_camera};
use camera_contract::frame_passport::{
    CaptureColorHints, ColorCorrectionGains, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, MissingCaptureMeta,
    StreamPassport,
};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::lens_shading::{LensShadingCalibrationState, NotCalibratedReason, ValidAreaOnSensor};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use isp_vulkan::saturation::{Raw10Frame, SceneContent, synthesize_raw10};
use raw_series::{
    BufferLayout, ClosingFacts, EnvironmentFacts, FrameHeader, RecordingEnvironment, RegionRequest, RequestedSeries,
    SeriesId, SeriesLength, SeriesOrigin, SeriesStamp, SeriesStart, SeriesTermination, SeriesWriter, SkipReason,
    SkippedFrame,
};
use shell_contract::clock::BoottimeNanos;

/// Ширина кадра тестовой серии (кратна 4 для RAW10; хватает сетке AWB видоискателя по умолчанию).
pub const WIDTH: u32 = 256;
/// Высота кадра.
pub const HEIGHT: u32 = 192;
/// Номера кадров камеры, которые записаны: кадр 2 пропущен (переполнение очереди), у кадра 3 нет метаданных.
pub const WRITTEN_SEQUENCES: [u64; 4] = [0, 1, 3, 4];
/// Номер кадра камеры, пропущенного при записи.
pub const SKIPPED_SEQUENCE: u64 = 2;
/// Усиления баланса, которые «назвал телефон» на кадрах с метаданными: R, G, G, B.
pub const PHONE_GAINS: [f32; 4] = [2.0, 1.0, 1.0, 1.6];

/// Устройство серии (как пишет телефон: `Build.MANUFACTURER Build.MODEL`): то же, что у таблицы шума репозитория,
/// чтобы стадии временного слоя получали модель шума и в тестах.
pub const TEST_DEVICE: &str = "OnePlus CPH2447";

const FIRST_TIMESTAMP_NANOS: i64 = 5_000_000_000;
const FRAME_INTERVAL_NANOS: i64 = 16_666_667;

/// Временный каталог: удаляется при выходе из теста.
pub struct TestDir(PathBuf);

impl TestDir {
    /// Новый пустой каталог.
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("isp-lab-test-{}-{label}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// Каталог.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // Уборка после теста: её ошибка на результат проверки не влияет.
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

/// Кадр RAW записанного кадра камеры `sequence` (разное зерно — разные кадры).
pub fn raw_of(sequence: u64) -> Raw10Frame {
    synthesize_raw10(
        PixelSize::new(WIDTH, HEIGHT),
        SceneContent::Natural {
            seed: 11 + sequence as u32,
        },
        0,
    )
    .unwrap()
}

/// Паспорт потока основной камеры (калибровка цвета из образца камеры, виньетирование не откалибровано).
pub fn stream_passport() -> Arc<StreamPassport> {
    stream_passport_for(PixelSize::new(WIDTH, HEIGHT))
}

/// Паспорт потока основной камеры для кадра другого размера (серии, которым нужен кадр больше 256×192).
pub fn stream_passport_for(size: PixelSize) -> Arc<StreamPassport> {
    let RawSupport::Supported(info) = main_wide_camera().capabilities.raw else {
        panic!("у образца основной камеры есть RAW");
    };
    Arc::new(StreamPassport {
        camera: camera_id("2"),
        raw_format: RawFormat::Raw10,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: ValidAreaOnSensor::whole_active_array(size),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [64; 4],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        lens_shading: LensShadingCalibrationState::NotCalibrated(NotCalibratedReason::NoCalibrationForCamera),
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).unwrap(),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: info.color_calibration.clone(),
    })
}

fn timestamp_of(sequence: u64) -> SensorTimestamp {
    SensorTimestamp::from_nanos(FIRST_TIMESTAMP_NANOS + FRAME_INTERVAL_NANOS * sequence as i64)
}

/// Заголовок кадра: у кадра камеры 3 метаданных нет, у остальных — с усилениями телефона.
fn header_for(sequence: u64) -> FrameHeader {
    let capture = if sequence == 3 {
        FrameCaptureMeta::Missing {
            reason: MissingCaptureMeta::PairingTimedOut,
        }
    } else {
        FrameCaptureMeta::Paired(FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(100 + sequence as i64),
                sensor_timestamp: Some(timestamp_of(sequence)),
                exposure_time: Some(Duration::from_nanos(8_333_333)),
                sensitivity_iso: Some(400),
                reported_frame_duration: None,
                rolling_shutter_skew: None,
                three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
            },
            color: CaptureColorHints {
                color_gains: Some(ColorCorrectionGains(PHONE_GAINS)),
                ..CaptureColorHints::default()
            },
        })
    };
    FrameHeader {
        sequence: FrameSequence(sequence),
        sensor_timestamp: timestamp_of(sequence),
        capture,
    }
}

fn facts() -> EnvironmentFacts {
    EnvironmentFacts {
        thermal: None,
        free_space_bytes: Some(10_000_000_000),
    }
}

/// Пишет серию в `root/<id>` (кадры камеры 0, 1, 3, 4; кадр 2 пропущен с причиной) и отдаёт её каталог.
pub fn write_series(root: &Path, id: &str) -> PathBuf {
    write_frames(
        root,
        id,
        WRITTEN_SEQUENCES[WRITTEN_SEQUENCES.len() - 1] + 1,
        Some(SKIPPED_SEQUENCE),
    )
}

/// Пишет серию из `frame_count` кадров подряд без пропусков.
pub fn write_long_series(root: &Path, id: &str, frame_count: u64) -> PathBuf {
    write_frames(root, id, frame_count, None)
}

fn write_frames(root: &Path, id: &str, sequence_count: u64, skipped: Option<u64>) -> PathBuf {
    let directory = root.join(id);
    let stride = WIDTH / 4 * 5;
    let start = SeriesStart {
        series_id: SeriesId(id.to_owned()),
        origin: SeriesOrigin::Scenario {
            name: "isp-lab-test".to_owned(),
        },
        requested: RequestedSeries {
            length: SeriesLength::Frames {
                count: sequence_count as u32,
            },
            regions: vec![RegionRequest::whole_buffer("full")],
        },
        environment: RecordingEnvironment {
            app_build: "isp-lab-test".to_owned(),
            device: TEST_DEVICE.to_owned(),
        },
        stream: stream_passport(),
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
    for sequence in 0..sequence_count {
        if Some(sequence) == skipped {
            writer
                .record_skip(SkippedFrame {
                    sequence: Some(FrameSequence(sequence)),
                    sensor_timestamp: Some(timestamp_of(sequence)),
                    reason: SkipReason::QueueOverflow,
                })
                .unwrap();
            continue;
        }
        let raw = raw_of(sequence);
        assert_eq!(raw.row_stride_bytes, stride, "синтетический кадр без хвоста строки");
        writer.write_frame(header_for(sequence), &raw.bytes).unwrap();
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
