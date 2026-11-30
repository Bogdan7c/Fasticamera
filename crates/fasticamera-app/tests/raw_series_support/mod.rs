//! Стенд сквозных тестов записи серий: НАСТОЯЩИЙ `RawFrameStream`, подставная камера с байтами кадров, настоящая
//! `RawSeriesSession` (рекордер, рабочий, затвор, плашка) на подставных портах платформы. Камера идёт в своём потоке
//! и отдаёт кадры, пока тест не остановит её; кадры одного цикла из `CYCLE` разных, так что две серии по `CYCLE`
//! кадров содержат одни и те же кадры, начатые с разных мест.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

pub mod gpu;

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{CaptureColorHints, FrameCaptureDetails, StreamPassport};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use fasticamera::series_recording::capture_service::SeriesLengthSource;
use fasticamera::series_recording::config::RawSeriesRuntimeConfig;
use fasticamera::series_recording::session::{RawSeriesSession, SessionParts, attach_lossless};
use raw_frame_stream::{
    OfferedFrame, ProducerFrame, RawFrameLease, RawFrameProducer, RawFrameStream, RawFrameStreamConfig, ReleaseFences,
    StreamEpoch, ViewfinderPoll,
};
use raw_series::RecordingEnvironment;
use raw_series_recorder::{
    FileFramesStorage, FrameBytes, FrameBytesPort, FrameReadFailure, FreeSpaceError, FreeSpacePort, LocalDateTime,
    RecorderStatus, WallClockPort, WallClockReading,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::commands::CommandOutcome;
use shell_contract::gravity::GravitySubscription;
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;
use shell_contract::motion::{
    AngularVelocity, GyroRequest, GyroSample, GyroSubscription, MotionRing, MotionSource, OrientationSubscription,
    SensorSourceError,
};
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptService};
use shell_contract::sync_fence::GpuWaitFence;
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError, ThermalStatus};

pub const FIRST_TIMESTAMP_NANOS: i64 = 10_000_000_000;
pub const FRAME_STEP_NANOS: i64 = 16_666_667;
pub const GYRO_STEP_NANOS: i64 = 2_500_000;
pub const WAIT: Duration = Duration::from_secs(20);
/// Разных кадров в цикле камеры.
pub const CYCLE: u64 = 6;

pub const BUFFER_SIZE: PixelSize = PixelSize::new(64, 48);
pub const ROW_STRIDE_BYTES: u32 = 96;
pub const BUFFER_BYTES: usize = ROW_STRIDE_BYTES as usize * 48;

pub fn timestamp_of(frame: u64) -> SensorTimestamp {
    SensorTimestamp::from_nanos(FIRST_TIMESTAMP_NANOS + FRAME_STEP_NANOS * frame as i64)
}

/// Байты кадра зависят только от места в цикле: кадры `n` и `n + CYCLE` одинаковы.
pub fn bytes_of_frame(frame: u64) -> Vec<u8> {
    let phase = frame % CYCLE;
    (0..BUFFER_BYTES)
        .map(|position| {
            (position as u8)
                .wrapping_mul(31)
                .wrapping_add((phase as u8).wrapping_mul(41))
                .wrapping_add((position / 7) as u8)
        })
        .collect()
}

/// Метаданные кадра: ISO зависит от места в цикле (по нему видно, чей это кадр).
pub fn capture_details_of(frame: u64) -> FrameCaptureDetails {
    FrameCaptureDetails {
        result: CaptureResultMeta {
            frame_number: FrameNumber(100 + frame as i64),
            sensor_timestamp: Some(timestamp_of(frame)),
            exposure_time: Some(Duration::from_nanos(8_333_333)),
            sensitivity_iso: Some(100 + (frame % CYCLE) as u32),
            reported_frame_duration: None,
            rolling_shutter_skew: None,
            three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
        },
        color: CaptureColorHints::default(),
    }
}

pub fn whole_buffer_area() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: BUFFER_SIZE,
    }
}

pub fn stream_passport() -> StreamPassport {
    StreamPassport {
        camera: camera_id("2"),
        raw_format: RawFormat::Raw10,
        buffer_size: BUFFER_SIZE,
        readout: ReadoutAspect::FourByThree,
        valid_area: whole_buffer_area(),
        sensor_area: camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(BUFFER_SIZE),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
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
        sensor_orientation: SensorOrientation::Degrees0,
        frame_rate: TargetFrameRate::new(60).expect("60 к/с допустимо"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    }
}

// ------------------------------------------------------------------ подставная камера

struct CameraFrame {
    payload: Arc<Vec<u8>>,
}

// SAFETY: указатель — адрес байт `Vec` внутри `Arc`, которым владеет кадр; пока кадр жив, байты на месте.
unsafe impl ProducerFrame for CameraFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        let pointer = NonNull::new(self.payload.as_ptr().cast_mut().cast::<c_void>()).expect("указатель байт");
        // SAFETY: см. выше.
        unsafe { BorrowedHardwareBuffer::from_raw(pointer) }
    }

    fn return_to_producer(self: Box<Self>, _release: ReleaseFences) {}
}

/// Реестр «указатель буфера → байты»: подставной аналог маппинга `AHardwareBuffer`.
#[derive(Default)]
pub struct BufferRegistry {
    buffers: Mutex<HashMap<usize, Arc<Vec<u8>>>>,
}

impl BufferRegistry {
    fn register(&self, payload: &Arc<Vec<u8>>) {
        self.buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(payload.as_ptr() as usize, Arc::clone(payload));
    }

    fn bytes_behind(&self, lease: &RawFrameLease) -> Option<Arc<Vec<u8>>> {
        let pointer = lease.hardware_buffer().as_ptr().as_ptr() as usize;
        self.buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&pointer)
            .cloned()
    }
}

/// Порт чтения буфера: байты из реестра (на ПК настоящий порт отвечает «не поддерживается»).
pub struct RegistryFrameBytes(pub Arc<BufferRegistry>);

impl FrameBytesPort for RegistryFrameBytes {
    fn with_frame_bytes(
        &self,
        lease: &RawFrameLease,
        visitor: &mut dyn FnMut(FrameBytes<'_>),
    ) -> Result<(), FrameReadFailure> {
        let bytes = self.0.bytes_behind(lease).ok_or_else(|| FrameReadFailure {
            message: "буфер кадра не найден в реестре".to_owned(),
        })?;
        visitor(FrameBytes {
            bytes: &bytes,
            row_stride_bytes: ROW_STRIDE_BYTES,
            width: BUFFER_SIZE.width,
            height: BUFFER_SIZE.height,
        });
        Ok(())
    }
}

pub struct FakeFreeSpace(pub Arc<AtomicU64>);

impl FreeSpacePort for FakeFreeSpace {
    fn free_bytes(&self, _directory: &Path) -> Result<u64, FreeSpaceError> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

pub struct FixedClock;

impl WallClockPort for FixedClock {
    fn now(&self) -> WallClockReading {
        WallClockReading {
            local: LocalDateTime {
                year: 2026,
                month: 11,
                day: 29,
                hour: 14,
                minute: 30,
                second: 5,
            },
            unix_millis: 1_795_000_000_000,
        }
    }
}

pub struct CoolPhone;

impl ThermalSource for CoolPhone {
    fn current_status(&self) -> Result<ThermalStatus, ThermalSourceError> {
        Ok(ThermalStatus::Light)
    }

    fn headroom(&self, _forecast: HeadroomForecast) -> ThermalHeadroom {
        ThermalHeadroom::Measured(0.5)
    }
}

/// Источник гироскопа: отдаёт подписку с кольцом, которое наполняет камера стенда.
pub struct FakeMotion(pub Arc<MotionRing>);

impl MotionSource for FakeMotion {
    fn start_gyro(&self, _request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        Ok(GyroSubscription::new(Arc::clone(&self.0), Box::new(())))
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "orientation" })
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "gravity" })
    }
}

/// Плашка оператора платформы: что показано и сколько раз сняли.
#[derive(Default)]
pub struct RecordingPrompts {
    pub shown: Mutex<Vec<OperatorPrompt>>,
}

impl OperatorPromptService for RecordingPrompts {
    fn show(&self, prompt: &OperatorPrompt) -> CommandOutcome {
        self.shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(prompt.clone());
        CommandOutcome::Queued
    }

    fn clear(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
}

pub struct FixedLength(pub Duration);

impl SeriesLengthSource for FixedLength {
    fn series_length(&self) -> Duration {
        self.0
    }
}

pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "fasticamera-series-e2e-{}-{label}-{unique}",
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
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ------------------------------------------------------------------ стенд

/// Всё, что нужно сквозному тесту: поток, камера в своём потоке, живая запись серий.
pub struct Stand {
    pub stream: RawFrameStream,
    pub passport: Arc<StreamPassport>,
    pub session: RawSeriesSession,
    pub prompts: Arc<RecordingPrompts>,
    pub root: TestDir,
    /// Эпоха потока подставной камеры (нужна, чтобы сообщить потоку о событиях её reader-а).
    epoch: StreamEpoch,
    camera: Option<CameraThread>,
}

struct CameraThread {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

/// Камера: отдаёт кадры, пока не остановлена; не отрывается от рекордера дальше пары кадров.
struct Camera {
    stream: RawFrameStream,
    producer: RawFrameProducer,
    epoch: StreamEpoch,
    registry: Arc<BufferRegistry>,
    motion: Arc<MotionRing>,
    offered: AtomicU64,
    gyro_cursor: AtomicI64,
    queued_before: AtomicU64,
}

impl Camera {
    fn offer_next(&self) {
        let frame = self.offered.fetch_add(1, Ordering::SeqCst);
        let payload = Arc::new(bytes_of_frame(frame));
        self.registry.register(&payload);
        let now = Instant::now();
        self.producer.offer_frame(
            self.epoch,
            OfferedFrame {
                sensor_timestamp: timestamp_of(frame),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(CameraFrame { payload }),
            },
            now,
        );
        self.producer
            .offer_capture_result(self.epoch, capture_details_of(frame), now);
        self.advance_gyro_to(timestamp_of(frame).as_nanos());
        // Рендер забирает кадр видоискателя и сразу отдаёт его: камера не должна упереться в видоискатель.
        if let ViewfinderPoll::NewFrame(lease) = self.stream.viewfinder().poll_for_vsync(Instant::now()) {
            lease.release_unused();
        }
    }

    fn advance_gyro_to(&self, nanos: i64) {
        let from = self.gyro_cursor.load(Ordering::SeqCst) + GYRO_STEP_NANOS;
        if nanos < from {
            return;
        }
        let mut time = from;
        while time <= nanos {
            self.motion.push(GyroSample {
                time: BoottimeNanos::from_nanos(time),
                velocity: AngularVelocity {
                    x_rad_per_s: (time % 1000) as f32,
                    y_rad_per_s: 0.0,
                    z_rad_per_s: 0.0,
                },
            });
            time += GYRO_STEP_NANOS;
        }
        self.gyro_cursor.store(time - GYRO_STEP_NANOS, Ordering::SeqCst);
    }
}

impl Stand {
    /// Собирает стенд и запускает камеру. `series_length` — длина серии затвора.
    pub fn start(label: &str, series_length: Duration) -> Self {
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_budget_bytes: 0,
            ..RawFrameStreamConfig::default()
        });
        let root = TestDir::new(label);
        let mut config: RawSeriesRuntimeConfig = serde_json::from_value(serde_json::json!({
            "directory": root.path(),
            "recorder": {
                "wait_tick_ms": 5, "first_frame_timeout_ms": 1000, "frame_stall_timeout_ms": 600,
                "free_space_reserve_bytes": 1000, "gyro_margin_before_ms": 30, "gyro_margin_after_ms": 30,
                "gyro_tail_wait_timeout_ms": 1000, "queue_depth": 8
            },
            "plate": {"refresh_interval_ms": 20, "refusal_hold_ms": 4000}
        }))
        .expect("конфиг стенда");
        config.recorder.fence_timeout_ms = 10;
        // Порядок приложения: подключить потребителя, потом начать поток.
        let lossless = attach_lossless(&stream, &config);
        let producer = stream.producer();
        let passport = Arc::new(stream_passport());
        let epoch = producer.begin_stream(Arc::clone(&passport)).epoch;
        let registry = Arc::new(BufferRegistry::default());
        let motion = Arc::new(MotionRing::new(4_000usize.try_into().expect("ёмкость")));
        let prompts = Arc::new(RecordingPrompts::default());
        let session = RawSeriesSession::start(SessionParts {
            config,
            lossless,
            stream_loss: Arc::new(stream.clone()),
            motion: Arc::new(FakeMotion(Arc::clone(&motion))),
            gyro_request: GyroRequest {
                rate: shell_contract::motion::SensorRate::new(std::num::NonZeroU32::new(400).expect("400 Гц")),
                retained: Duration::from_secs(5),
            },
            thermal: Arc::new(CoolPhone),
            platform_prompts: Arc::clone(&prompts) as _,
            series_length: Arc::new(FixedLength(series_length)),
            environment: RecordingEnvironment {
                app_build: "test".to_owned(),
                device: "fake".to_owned(),
            },
            frame_bytes: Box::new(RegistryFrameBytes(Arc::clone(&registry))),
            free_space: Arc::new(FakeFreeSpace(Arc::new(AtomicU64::new(10 * 1024 * 1024 * 1024)))),
            wall_clock: Arc::new(FixedClock),
            frames_storage: Arc::new(FileFramesStorage),
        })
        .expect("запись серий поднимается");
        let camera = Arc::new(Camera {
            stream: stream.clone(),
            producer,
            epoch,
            registry,
            motion,
            offered: AtomicU64::new(0),
            gyro_cursor: AtomicI64::new(FIRST_TIMESTAMP_NANOS - 200_000_000),
            queued_before: AtomicU64::new(0),
        });
        let mut stand = Self {
            stream,
            passport,
            session,
            prompts,
            root,
            epoch,
            camera: None,
        };
        stand.start_camera(camera);
        stand
    }

    fn start_camera(&mut self, camera: Arc<Camera>) {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let recorder = self.session.access().recorder;
        let handle = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                // Не уходим от рекордера дальше пары кадров: переполнения очереди этот тест не проверяет.
                let outstanding = |progress_handled: u64| {
                    camera
                        .stream
                        .counters()
                        .lossless_frames_queued
                        .saturating_sub(camera.queued_before.load(Ordering::SeqCst))
                        .saturating_sub(progress_handled)
                };
                match recorder.status() {
                    RecorderStatus::Recording(progress) => {
                        if outstanding(progress.frames_written + progress.frames_skipped) > 2 {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                    }
                    RecorderStatus::AwaitingFirstFrame => {
                        camera
                            .queued_before
                            .store(camera.stream.counters().lossless_frames_queued, Ordering::SeqCst);
                    }
                    RecorderStatus::Idle { .. } => {}
                }
                camera.offer_next();
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        self.camera = Some(CameraThread { stop, handle });
    }

    /// Останавливает камеру (кадры больше не идут).
    pub fn stop_camera(&mut self) {
        if let Some(camera) = self.camera.take() {
            camera.stop.store(true, Ordering::SeqCst);
            camera.handle.join().expect("поток камеры не упал");
        }
    }

    /// Reader камеры упёрся в предел пула: кадр задержан (камера отдаст его следующим, со своей меткой).
    pub fn note_reader_pool_exhausted(&self) {
        self.stream.producer().note_pool_exhausted(self.epoch);
    }

    /// Каталог серий.
    pub fn series_root(&self) -> PathBuf {
        self.root.path().join("raw-series")
    }
}

impl Drop for Stand {
    fn drop(&mut self) {
        self.stop_camera();
    }
}

/// Ждёт условие до `WAIT`.
pub fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}
