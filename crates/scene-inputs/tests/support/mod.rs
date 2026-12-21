//! Заготовки тестов читателя входов: сцена настоящим писателем формата и журнал настоящей службой журнала.
//!
//! Порядок такой же, как у приложения: сцена создаётся, службе журнала дают её каталог, записи идут, журнал
//! закрывается, и только потом сцена закрывается и запечатывает файл журнала. Поэтому порчу журнала делают ДО
//! закрытия сцены: печать манифеста должна быть верной, иначе проверит её читатель формата, а не читатель входов.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

pub mod journal;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{
    CaptureColorHints, FrameCaptureDetails, FrameCaptureMeta, FrameSequence, StreamPassport,
};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::lens_shading::{LensShadingCalibrationState, NotCalibratedReason, ValidAreaOnSensor};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use raw_series::scene::synthetic::sensor_descriptor;
use raw_series::scene::{
    CameraLossBefore, ConfigPart, JournalAtClosing, SceneClosing, SceneEnding, SceneFrameHeader, SceneFrameOutcome,
    SceneFrameRef, SceneId, SceneLimits, SceneStart, SceneStream, SceneWriter, SensorKind, SensorSample, StreamSource,
    WarmUpPlan,
};
use raw_series::{
    BufferLayout, EnvironmentFacts, FrameHeader, RecordingEnvironment, RegionRequest, SeriesOrigin, SeriesStamp,
    ThermalFacts,
};
use shell_contract::clock::BoottimeNanos;

/// Номер тестовой сцены: он же имя журнала в каталоге сцены (`<номер>.journal.jsonl`).
pub const SCENE_ID: &str = "20261221-inputs";
/// Метка сенсора кадра с индексом 0.
pub const FIRST_FRAME_NS: i64 = 5_000_000_000;
/// Шаг кадра, нс (60 к/с).
pub const FRAME_STEP_NS: i64 = 16_666_667;
/// Номер камеры первого кадра сцены.
pub const FIRST_SEQUENCE: u64 = 100;
/// Сколько кадров в сцене.
pub const FRAME_COUNT: u64 = 10;
/// Индекс кадра, на котором кончается разгон (он первый кадр полезной части).
pub const WARM_UP_ENDS_AT_FRAME: u64 = 4;

const WIDTH: u32 = 16;
const HEIGHT: u32 = 8;
const ROW_STRIDE: u32 = 24;

/// Метка сенсора кадра с индексом `index`; для индекса -1 это кадр ДО первого кадра сцены.
pub fn frame_time(index: i64) -> i64 {
    FIRST_FRAME_NS + FRAME_STEP_NS * index
}

/// Номер кадра камеры у кадра с индексом `index`.
pub fn sequence_of(index: i64) -> u64 {
    FIRST_SEQUENCE.checked_add_signed(index).expect("номер умещается")
}

/// Временный каталог теста с уборкой.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("scene-inputs-test-{}-{label}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).expect("создать временный каталог");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Путь внутри каталога (сам не создаётся).
    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // Уборка после теста: ошибка удаления на результат проверки не влияет.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Как кончается сцена и что с журналом при закрытии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneFinish<'text> {
    /// Закрыта, журнал привязан; байты журнала кладутся в каталог до закрытия.
    ClosedWithJournal(&'text str),
    /// Закрыта, приложение записало, что журнала при ней нет.
    ClosedWithoutJournal,
    /// Оборвана: писатель брошен без закрытия; журнал, если он есть, лежит под точным именем.
    Abandoned { journal: Option<&'text str> },
}

/// Имя файла журнала в каталоге сцены.
pub fn journal_file_name() -> String {
    format!("{SCENE_ID}.journal.jsonl")
}

/// Пишет сцену из `FRAME_COUNT` кадров главной камеры, гироскопа, снимка настроек и (по желанию) журнала.
pub fn write_scene(scene: &Path, finish: SceneFinish<'_>) {
    let mut writer = SceneWriter::create(scene, scene_start()).expect("создать сцену");
    writer
        .open_stream(SceneStream::Main, main_stream_source())
        .expect("открыть поток");
    writer
        .store_config(ConfigPart::AppSettings, "{\"video\":{\"fps\":60}}")
        .expect("снимок настроек");
    let gyro = writer
        .open_sensor(sensor_descriptor(SensorKind::Gyroscope, Some(400.0)))
        .expect("гироскоп");
    let gyro_samples: Vec<SensorSample> = (0..40)
        .map(|step| {
            let time = BoottimeNanos::from_nanos(FIRST_FRAME_NS - 100_000_000 + step * 12_500_000);
            SensorSample::new(time, &[0.01 * step as f32, 0.0, -0.5]).expect("три числа")
        })
        .collect();
    writer.append_sensor(gyro, &gyro_samples).expect("отсчёты гироскопа");
    for index in 0..FRAME_COUNT {
        write_frame(&mut writer, index);
        if index == WARM_UP_ENDS_AT_FRAME {
            writer
                .mark_warm_up_end(frame_ref(index))
                .expect("отметка конца разгона");
        }
    }
    match finish {
        SceneFinish::ClosedWithJournal(text) => {
            std::fs::write(scene.join(journal_file_name()), text).expect("положить журнал");
            let _summary = writer
                .finish(closing(JournalAtClosing::InSceneDirectory {
                    file_name: journal_file_name(),
                }))
                .expect("закрыть сцену");
        }
        SceneFinish::ClosedWithoutJournal => {
            let _summary = writer
                .finish(closing(JournalAtClosing::Missing {
                    reason: "журнал выключен в настройках".to_owned(),
                }))
                .expect("закрыть сцену");
        }
        SceneFinish::Abandoned { journal } => {
            if let Some(text) = journal {
                std::fs::write(scene.join(journal_file_name()), text).expect("положить журнал");
            }
            drop(writer);
        }
    }
}

fn write_frame(writer: &mut SceneWriter, index: u64) {
    let index = i64::try_from(index).expect("индекс умещается");
    let header = SceneFrameHeader {
        frame: FrameHeader {
            sequence: FrameSequence(sequence_of(index)),
            sensor_timestamp: SensorTimestamp::from_nanos(frame_time(index)),
            capture: FrameCaptureMeta::Paired(FrameCaptureDetails {
                result: CaptureResultMeta {
                    frame_number: FrameNumber(7_000 + index),
                    sensor_timestamp: Some(SensorTimestamp::from_nanos(frame_time(index))),
                    exposure_time: Some(Duration::from_nanos(8_000_000)),
                    sensitivity_iso: Some(400),
                    reported_frame_duration: None,
                    rolling_shutter_skew: Some(Duration::from_micros(13_660)),
                    three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
                },
                color: CaptureColorHints::default(),
            }),
        },
        camera_loss_before: CameraLossBefore::OnPace,
    };
    let bytes = frame_bytes(index);
    match writer
        .write_frame(SceneStream::Main, header, &bytes)
        .expect("кадр принят")
    {
        SceneFrameOutcome::Written(_) => {}
        SceneFrameOutcome::SceneFull => panic!("кадр {index} не записан: предел объёма"),
    }
}

/// Байты кадра с индексом `index`: зависят от индекса, чтобы подмену кадра было видно.
pub fn frame_bytes(index: i64) -> Vec<u8> {
    (0..u64::from(ROW_STRIDE) * u64::from(HEIGHT))
        .map(|position| ((position * 31 + index as u64 * 17) % 251) as u8 + 1)
        .collect()
}

fn frame_ref(index: u64) -> SceneFrameRef {
    let index = i64::try_from(index).expect("индекс умещается");
    SceneFrameRef {
        stream: SceneStream::Main,
        sequence: FrameSequence(sequence_of(index)),
        sensor_timestamp: SensorTimestamp::from_nanos(frame_time(index)),
    }
}

fn scene_start() -> SceneStart {
    SceneStart {
        scene_id: SceneId::new(SCENE_ID).expect("номер сцены годится"),
        origin: SeriesOrigin::Scenario {
            name: "test".to_owned(),
        },
        environment: RecordingEnvironment {
            app_build: "test-build 0.1.0".to_owned(),
            device: "test-device".to_owned(),
        },
        build_revision: Some("abc123".to_owned()),
        started: SeriesStamp {
            boottime: BoottimeNanos::from_nanos(FIRST_FRAME_NS - 200_000_000),
            wall_clock_millis: 1_800_000_000_000,
        },
        start_facts: environment_facts(),
        limits: SceneLimits {
            scene_bytes: u64::MAX,
            segment_bytes: u64::MAX,
        },
        warm_up: WarmUpPlan {
            duration_nanos: 3_000_000_000,
        },
    }
}

fn closing(journal: JournalAtClosing) -> SceneClosing {
    SceneClosing {
        ending: SceneEnding::Stopped,
        end_facts: environment_facts(),
        journal,
        reader_pool_exhaustions: 0,
    }
}

fn environment_facts() -> EnvironmentFacts {
    EnvironmentFacts {
        thermal: Some(ThermalFacts {
            status: "none".to_owned(),
            headroom: Some(0.5),
        }),
        free_space_bytes: Some(10_000_000_000),
    }
}

fn main_stream_source() -> StreamSource {
    let size = PixelSize::new(WIDTH, HEIGHT);
    let passport = StreamPassport {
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
        lens_shading: LensShadingCalibrationState::NotCalibrated(NotCalibratedReason::NoCalibrationForCamera),
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).expect("60 к/с"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    };
    StreamSource {
        passport: Arc::new(passport),
        buffer: BufferLayout {
            format: RawFormat::Raw10,
            width: WIDTH,
            height: HEIGHT,
            row_stride_bytes: ROW_STRIDE,
            buffer_bytes: u64::from(ROW_STRIDE) * u64::from(HEIGHT),
        },
        regions: vec![RegionRequest::whole_buffer("full")],
    }
}
