//! Стенд тестов рекордера: НАСТОЯЩИЙ `RawFrameStream` с подставной камерой, которая отдаёт кадры
//! с байтами, и подставные порты платформы. Всё остальное — настоящее: очередь, лизинги,
//! поток записи, писатель и читатель серии.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod storage;

#[allow(unused_imports)]
pub use storage::{
    LimitedStorage, OpenGateOnDrop, ScriptedStorage, SinkBehavior, SinkProbe, SyncFailingStorage, WriteGate,
};

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::{CaptureColorHints, FrameCaptureDetails, StreamPassport};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use raw_frame_stream::{
    OfferedFrame, ProducerFrame, RawFrameLease, RawFrameProducer, RawFrameStream, RawFrameStreamConfig, ReleaseFences,
    StreamEpoch, ViewfinderPoll,
};
use raw_series::{FrameIndex, RecordingEnvironment, SeriesReader};
use raw_series_recorder::{
    FileFramesStorage, FrameBytes, FrameBytesPort, FrameReadFailure, FramesStoragePort, FreeSpaceError, FreeSpacePort,
    LocalDateTime, RecorderConfig, RecorderHandle, RecorderParts, RecorderStatus, SeriesRecorder, WallClockPort,
    WallClockReading,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;
use shell_contract::motion::{AngularVelocity, GyroSample, MotionRing};
use shell_contract::sync_fence::GpuWaitFence;
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError, ThermalStatus};

/// Метка сенсора кадра 0: 10 с после загрузки.
pub const FIRST_TIMESTAMP_NANOS: i64 = 10_000_000_000;
/// Шаг меток сенсора: 60 к/с (16 666 667 нс).
pub const FRAME_STEP_NANOS: i64 = 16_666_667;
/// Шаг гироскопа: 400 Гц.
pub const GYRO_STEP_NANOS: i64 = 2_500_000;
/// Сколько ждём асинхронных событий в тестах, прежде чем признать зависание.
pub const WAIT: Duration = Duration::from_secs(10);

/// Размер буфера теста: ширина кратна 4 (RAW10), шаг строки с запасом сверх 5 байт на 4 пикселя.
pub const BUFFER_SIZE: PixelSize = PixelSize::new(64, 48);
pub const ROW_STRIDE_BYTES: u32 = 96;
pub const BUFFER_BYTES: usize = ROW_STRIDE_BYTES as usize * 48;

pub fn timestamp_of(frame: u64) -> SensorTimestamp {
    SensorTimestamp::from_nanos(FIRST_TIMESTAMP_NANOS + FRAME_STEP_NANOS * frame as i64)
}

/// Номер кадра по метке (обратное к `timestamp_of`).
pub fn frame_of(timestamp: SensorTimestamp) -> u64 {
    ((timestamp.as_nanos() - FIRST_TIMESTAMP_NANOS) / FRAME_STEP_NANOS) as u64
}

/// Детерминированные байты кадра: зависят от кадра и позиции (в том числе от хвоста строки).
pub fn bytes_of_frame(frame: u64) -> Vec<u8> {
    (0..BUFFER_BYTES)
        .map(|position| {
            (position as u8)
                .wrapping_mul(31)
                .wrapping_add((frame as u8).wrapping_mul(7))
                .wrapping_add(1)
        })
        .collect()
}

/// Результат запроса камеры для кадра: по нему видно, чьи это метаданные.
pub fn capture_details_of(frame: u64) -> FrameCaptureDetails {
    FrameCaptureDetails {
        result: CaptureResultMeta {
            frame_number: FrameNumber(100 + frame as i64),
            sensor_timestamp: Some(timestamp_of(frame)),
            exposure_time: Some(Duration::from_nanos(8_333_333)),
            sensitivity_iso: Some(100 + frame as u32),
            reported_frame_duration: None,
            rolling_shutter_skew: None,
            three_a: ThreeAResultState::unreported(RequestOrigin::Repeating),
        },
        color: CaptureColorHints::default(),
    }
}

pub fn stream_passport(valid_area: PixelRect) -> StreamPassport {
    StreamPassport {
        camera: camera_id("2"),
        raw_format: RawFormat::Raw10,
        buffer_size: BUFFER_SIZE,
        readout: ReadoutAspect::FourByThree,
        valid_area,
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
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(60).expect("60 к/с допустимо"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    }
}

pub fn whole_buffer_area() -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: BUFFER_SIZE,
    }
}

// ---------------------------------------------------------------- подставная камера

/// Кадр камеры с байтами: указатель буфера — адрес собственных байт, по нему порт находит кадр.
struct CameraFrame {
    payload: Arc<Vec<u8>>,
}

// SAFETY: указатель указывает на кучу `Vec`, которым владеет `Arc` внутри кадра; пока кадр жив
// (до `return_to_producer`), байты на месте и не двигаются.
unsafe impl ProducerFrame for CameraFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        let pointer = NonNull::new(self.payload.as_ptr().cast_mut().cast::<c_void>()).expect("указатель байт кадра");
        // SAFETY: см. выше — байты живут, пока жив `self`.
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

// ---------------------------------------------------------------- подставные порты

/// Ворота: пока их не откроют, порт чтения стоит. Нужны, чтобы переполнение очереди было точным,
/// а не зависело от скорости машины.
#[derive(Default)]
pub struct ReadGate {
    permits: Mutex<usize>,
    changed: Condvar,
    enabled: std::sync::atomic::AtomicBool,
}

impl ReadGate {
    /// Включает ворота: каждое чтение ждёт разрешения.
    pub fn close(&self) {
        self.enabled.store(true, Ordering::SeqCst);
    }

    /// Разрешает ещё `reads` чтений.
    pub fn allow(&self, reads: usize) {
        *self.permits.lock().unwrap_or_else(PoisonError::into_inner) += reads;
        self.changed.notify_all();
    }

    /// Снимает ворота совсем.
    pub fn open_for_good(&self) {
        self.enabled.store(false, Ordering::SeqCst);
        self.changed.notify_all();
    }

    fn pass(&self) {
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        let mut permits = self.permits.lock().unwrap_or_else(PoisonError::into_inner);
        while *permits == 0 && self.enabled.load(Ordering::SeqCst) {
            permits = self.changed.wait(permits).unwrap_or_else(PoisonError::into_inner);
        }
        *permits = permits.saturating_sub(1);
    }
}

/// Порт чтения буфера: достаёт байты кадра из реестра, умеет «ломаться» на выбранных кадрах.
pub struct FakeFrameBytes {
    registry: Arc<BufferRegistry>,
    pub gate: Arc<ReadGate>,
    /// Номера кадров потока, чьё чтение завершается ошибкой.
    pub failing_sequences: Arc<Mutex<HashSet<u64>>>,
    pub reads: Arc<AtomicUsize>,
    /// Номер кадра потока, на котором порт паникует (`u64::MAX` — нигде).
    pub panic_on_sequence: Arc<AtomicU64>,
    /// Кадры, на которых порт СНАЧАЛА отдаёт байты замыканию, а потом всё равно возвращает `Err`
    /// (нарушение контракта порта: «записано» и «ошибка» одновременно).
    pub error_after_visit_sequences: Arc<Mutex<HashSet<u64>>>,
    /// Сколько микросекунд «читает» порт каждый кадр (копия из маппинга камеры).
    pub port_delay_micros: Arc<AtomicU64>,
}

impl FrameBytesPort for FakeFrameBytes {
    fn with_frame_bytes(
        &self,
        lease: &RawFrameLease,
        visitor: &mut dyn FnMut(FrameBytes<'_>),
    ) -> Result<(), FrameReadFailure> {
        self.gate.pass();
        let delay = self.port_delay_micros.load(Ordering::SeqCst);
        if delay > 0 {
            std::thread::sleep(Duration::from_micros(delay));
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        let sequence = lease.passport().sequence.0;
        if self.panic_on_sequence.load(Ordering::SeqCst) == sequence {
            panic!("подставная паника порта на кадре {sequence}");
        }
        if self
            .failing_sequences
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&sequence)
        {
            return Err(FrameReadFailure {
                message: format!("подставной сбой чтения кадра {sequence}"),
            });
        }
        let bytes = self.registry.bytes_behind(lease).ok_or_else(|| FrameReadFailure {
            message: "буфер кадра не найден в реестре".to_owned(),
        })?;
        visitor(FrameBytes {
            bytes: &bytes,
            row_stride_bytes: ROW_STRIDE_BYTES,
            width: BUFFER_SIZE.width,
            height: BUFFER_SIZE.height,
        });
        if self
            .error_after_visit_sequences
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&sequence)
        {
            return Err(FrameReadFailure {
                message: format!("подставной сбой порта ПОСЛЕ чтения кадра {sequence}"),
            });
        }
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

// ---------------------------------------------------------------- временный каталог

pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(label: &str) -> Self {
        Self::new_in(&std::env::temp_dir(), label)
    }

    /// Каталог внутри `base`: нужен, когда тесту важна настоящая файловая система (в `/tmp` бывает `tmpfs`).
    pub fn new_in(base: &Path, label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("raw-series-recorder-{}-{label}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).expect("создать временный каталог");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Каталоги внутри (серии).
    pub fn entries(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.0)
            .expect("прочитать каталог")
            .map(|entry| entry.expect("запись каталога").path())
            .collect()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------- стенд

/// Настройки стенда; по умолчанию — «нормальный телефон»: места много, хранилище — файл.
pub struct RigOptions {
    pub queue_depth: usize,
    pub valid_area: PixelRect,
    pub free_space_bytes: u64,
    pub storage: Arc<dyn FramesStoragePort>,
    /// Ёмкость кольца гироскопа, показаний.
    pub gyro_ring_capacity: usize,
    pub gate_closed: bool,
    /// Сколько ячеек в пуле конвейера записи.
    pub staging_slots: usize,
    /// Сколько ждать возврата ячейки от флеша, мс.
    pub staging_wait_timeout_ms: u32,
    /// Где создать каталог серий; `None` — во временном каталоге системы.
    pub base_directory: Option<PathBuf>,
}

impl Default for RigOptions {
    fn default() -> Self {
        Self {
            queue_depth: 4,
            valid_area: whole_buffer_area(),
            free_space_bytes: 10 * 1024 * 1024 * 1024,
            storage: Arc::new(FileFramesStorage),
            gyro_ring_capacity: 4_000,
            gate_closed: false,
            staging_slots: 4,
            staging_wait_timeout_ms: 3_000,
            base_directory: None,
        }
    }
}

pub fn test_config(queue_depth: usize) -> RecorderConfig {
    RecorderConfig {
        wait_tick_ms: 5,
        first_frame_timeout_ms: 400,
        frame_stall_timeout_ms: 600,
        free_space_reserve_bytes: 1_000,
        gyro_margin_before_ms: 30,
        gyro_margin_after_ms: 30,
        gyro_tail_wait_timeout_ms: 1_000,
        queue_depth: queue_depth.try_into().expect("глубина больше нуля"),
        ..RecorderConfig::default()
    }
}

pub struct Rig {
    pub stream: RawFrameStream,
    pub producer: RawFrameProducer,
    pub epoch: StreamEpoch,
    pub passport: Arc<StreamPassport>,
    pub registry: Arc<BufferRegistry>,
    pub gate: Arc<ReadGate>,
    pub failing_sequences: Arc<Mutex<HashSet<u64>>>,
    pub reads: Arc<AtomicUsize>,
    pub panic_on_sequence: Arc<AtomicU64>,
    pub error_after_visit_sequences: Arc<Mutex<HashSet<u64>>>,
    pub port_delay_micros: Arc<AtomicU64>,
    pub free_space: Arc<AtomicU64>,
    pub motion: Arc<MotionRing>,
    pub root: TestDir,
    pub recorder: RecorderHandle,
    /// Сколько кадров камера уже отдала (следующий получит этот номер).
    pub offered: AtomicU64,
    /// Метка последнего показания гироскопа, которое стенд уже дал кольцу.
    gyro_cursor: AtomicI64,
    /// Сколько кадров очередь рекордера приняла до начала текущей серии (серий в стенде может быть несколько).
    queued_before_series: AtomicU64,
}

impl Rig {
    pub fn new(label: &str) -> Self {
        Self::with_options(label, RigOptions::default())
    }

    pub fn with_options(label: &str, options: RigOptions) -> Self {
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_budget_bytes: 0,
            ..RawFrameStreamConfig::default()
        });
        let config = RecorderConfig {
            staging_slots: options.staging_slots.try_into().expect("ячеек больше нуля"),
            staging_wait_timeout_ms: options.staging_wait_timeout_ms,
            ..test_config(options.queue_depth)
        };
        // Порядок приложения: подключить потребителя, потом начать поток (пул вырастет на очередь).
        let lossless = stream.attach_lossless_consumer(config.queue_plan());
        let producer = stream.producer();
        let passport = Arc::new(stream_passport(options.valid_area));
        let epoch = producer.begin_stream(Arc::clone(&passport)).epoch;

        let registry = Arc::new(BufferRegistry::default());
        let gate = Arc::new(ReadGate::default());
        if options.gate_closed {
            gate.close();
        }
        let failing_sequences = Arc::new(Mutex::new(HashSet::new()));
        let reads = Arc::new(AtomicUsize::new(0));
        let panic_on_sequence = Arc::new(AtomicU64::new(u64::MAX));
        let error_after_visit_sequences = Arc::new(Mutex::new(HashSet::new()));
        let port_delay_micros = Arc::new(AtomicU64::new(0));
        let free_space = Arc::new(AtomicU64::new(options.free_space_bytes));
        let motion = Arc::new(MotionRing::new(
            options
                .gyro_ring_capacity
                .try_into()
                .expect("ёмкость кольца больше нуля"),
        ));
        let root = match &options.base_directory {
            Some(base) => TestDir::new_in(base, label),
            None => TestDir::new(label),
        };
        let recorder = SeriesRecorder::start(RecorderParts {
            lossless,
            series_root: root.path().to_owned(),
            config,
            environment: RecordingEnvironment {
                app_build: "test".to_owned(),
                device: "fake".to_owned(),
            },
            frame_bytes: Box::new(FakeFrameBytes {
                registry: Arc::clone(&registry),
                gate: Arc::clone(&gate),
                failing_sequences: Arc::clone(&failing_sequences),
                reads: Arc::clone(&reads),
                panic_on_sequence: Arc::clone(&panic_on_sequence),
                error_after_visit_sequences: Arc::clone(&error_after_visit_sequences),
                port_delay_micros: Arc::clone(&port_delay_micros),
            }),
            free_space: Arc::new(FakeFreeSpace(Arc::clone(&free_space))),
            wall_clock: Arc::new(FixedClock),
            stream_loss: Arc::new(stream.clone()),
            frames_storage: options.storage,
            motion: Arc::clone(&motion),
            thermal: Arc::new(CoolPhone),
        })
        .expect("рекордер запускается");
        Self {
            stream,
            producer,
            epoch,
            passport,
            registry,
            gate,
            failing_sequences,
            reads,
            panic_on_sequence,
            error_after_visit_sequences,
            port_delay_micros,
            free_space,
            motion,
            root,
            recorder,
            offered: AtomicU64::new(0),
            queued_before_series: AtomicU64::new(0),
            gyro_cursor: AtomicI64::new(FIRST_TIMESTAMP_NANOS - 200_000_000),
        }
    }

    /// Камера отдаёт следующий кадр (с метаданными): он доходит до раздачи потребителям.
    pub fn offer_next_frame(&self) -> u64 {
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
        // Гироскоп идёт вместе со временем кадров: показания до метки кадра уже в кольце.
        self.advance_gyro_to(timestamp_of(frame).as_nanos());
        frame
    }

    /// Камера не донесла `count` кадров (HAL потерял буферы): их метки пропускаются, поток их не видит.
    pub fn skip_camera_frames(&self, count: u64) {
        self.offered.fetch_add(count, Ordering::SeqCst);
    }

    /// Датчик «дошёл» до метки `nanos`: в кольцо ложатся показания 400 Гц после прошлого курсора.
    pub fn advance_gyro_to(&self, nanos: i64) {
        let from = self.gyro_cursor.load(Ordering::SeqCst) + GYRO_STEP_NANOS;
        if nanos >= from {
            self.push_gyro(from, nanos);
            self.gyro_cursor
                .store(nanos - (nanos - from) % GYRO_STEP_NANOS, Ordering::SeqCst);
        }
    }

    /// Кадры в очереди рекордера, которые он ещё не учёл. Пока их больше двух, камера ждёт:
    /// очередь не должна переполниться без явного желания теста.
    fn wait_for_room_in_queue(&self) {
        wait_for("в очереди рекордера есть место", || match self.recorder.status() {
            RecorderStatus::Recording(progress) => {
                let handled = progress.frames_written + progress.frames_skipped;
                let queued =
                    self.stream.counters().lossless_frames_queued - self.queued_before_series.load(Ordering::SeqCst);
                queued.saturating_sub(handled) <= 2
            }
            RecorderStatus::Idle { .. } => true,
            RecorderStatus::AwaitingFirstFrame => false,
        });
    }

    /// Отдаёт `count` кадров с оглядкой на очередь; возвращает, сколько кадров получил видоискатель.
    pub fn offer_frames_paced(&self, count: u64) -> u64 {
        let mut viewfinder_frames = 0;
        for _ in 0..count {
            self.wait_for_room_in_queue();
            self.offer_next_frame();
            viewfinder_frames += u64::from(self.poll_viewfinder());
        }
        viewfinder_frames
    }

    /// Камера работает, пока серия не закроется (не больше `limit` кадров). Возвращает кадры видоискателя.
    pub fn feed_until_idle(&self, limit: u64) -> u64 {
        let mut viewfinder_frames = 0;
        for _ in 0..limit {
            if matches!(self.recorder.status(), RecorderStatus::Idle { .. }) {
                return viewfinder_frames;
            }
            viewfinder_frames += self.offer_frames_paced(1);
            // Камера не быстрее реального времени: гироскоп и закрывающий хвост серии идут по часам.
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("серия не закрылась за {limit} кадров: {:?}", self.recorder.status());
    }

    /// Кадр видоискателя: берём и сразу возвращаем (так делает рендер). Возвращает, получили ли.
    pub fn poll_viewfinder(&self) -> bool {
        match self.stream.viewfinder().poll_for_vsync(Instant::now()) {
            ViewfinderPoll::NewFrame(lease) => {
                lease.release_unused();
                true
            }
            ViewfinderPoll::NoNewFrame | ViewfinderPoll::StreamInactive => false,
        }
    }

    /// Ждёт, пока рекордер учтёт (записал или назвал пропуском) не меньше `handled` кадров серии.
    pub fn wait_for_handled(&self, handled: u64) {
        wait_for("рекордер учёл кадры", || {
            match self.recorder.status() {
                RecorderStatus::Recording(progress) => progress.frames_written + progress.frames_skipped >= handled,
                RecorderStatus::Idle { .. } => true,
                RecorderStatus::AwaitingFirstFrame => false,
            }
        });
    }

    /// Начинает серию: пока `begin` ждёт первый кадр, камера отдаёт кадры. Кадр, отданный до того,
    /// как рекордер включил приём, потребителю не достаётся (так устроен поток), поэтому камера
    /// отдаёт кадры, пока очередь рекордера не примет первый. Номер первого записанного кадра
    /// тесты читают из серии, а не предполагают.
    pub fn begin_with_first_frame(
        &self,
        request: raw_series_recorder::SeriesRequest,
    ) -> raw_series_recorder::BeginOutcome {
        self.queued_before_series
            .store(self.stream.counters().lossless_frames_queued, Ordering::SeqCst);
        std::thread::scope(|scope| {
            let begin = scope.spawn(|| self.recorder.begin(request));
            wait_for("рекордер принял команду", || {
                !matches!(self.recorder.status(), RecorderStatus::Idle { .. })
            });
            // Приём включается сразу после приёма команды; запас в миллисекунды отделяет «не успели» от «не будет».
            std::thread::sleep(Duration::from_millis(20));
            let deadline = Instant::now() + WAIT;
            while !begin.is_finished() && Instant::now() < deadline {
                let queued_before = self.stream.counters().lossless_frames_queued;
                self.offer_next_frame();
                if self.stream.counters().lossless_frames_queued > queued_before {
                    break;
                }
            }
            begin.join().expect("поток begin не упал")
        })
    }

    /// Закрытая серия: ждём конец и открываем читателем.
    pub fn finished_series(&self) -> (raw_series_recorder::LastSeries, SeriesReader) {
        assert!(self.recorder.wait_idle(WAIT), "серия не закончилась за {WAIT:?}");
        let RecorderStatus::Idle { last: Some(last) } = self.recorder.status() else {
            panic!("после серии ждали итог последней серии");
        };
        let reader = SeriesReader::open(&last.directory).expect("серия читается");
        (last, reader)
    }

    /// Гироскоп 400 Гц от метки `from_nanos` до `to_nanos` включительно (по часам BOOTTIME, как метки кадров).
    pub fn push_gyro(&self, from_nanos: i64, to_nanos: i64) {
        let mut time = from_nanos;
        while time <= to_nanos {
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
    }

    /// Главный инвариант лизинга: ничего не утекло и не висит.
    pub fn assert_no_leaked_leases(&self) {
        // Кадр в ячейке видоискателя — законно удержанный буфер; рендер забирает его при ближайшем vsync.
        while self.poll_viewfinder() {}
        let counters = self.stream.counters();
        assert_eq!(counters.leaked_leases, 0, "утечка лизингов: {counters:?}");
        assert_eq!(
            counters.frames_outstanding, 0,
            "кадры не вернулись камере: {counters:?}"
        );
    }

    pub fn read_frame(reader: &mut SeriesReader, index: u64) -> raw_series::RecordedFrame {
        reader.read_frame(FrameIndex(index)).expect("кадр читается")
    }
}

/// Ждёт условие до `WAIT`; по таймауту — паника с названием события.
pub fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}
