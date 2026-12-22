//! Подставной ЖИВОЙ источник кадров: бэкенд движка `camera-core::fake` и поток, играющий сенсор. Кадры он пишет
//! в буферы видеокарты, которые даёт настольная сборка, — упакованный RAW10, как у камеры телефона.
//!
//! Картинка кадра известна: красные ячейки мозаики ярче остальных (кадр на экране красный), а яркость у буферов
//! пула разная — картинка меняется от кадра к кадру. Перемотки и повтора у живого источника нет; транспорт
//! записи изображает отдельный [`StubTransport`], только запоминающий команды.

use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use camera_contract::capabilities::{LensShading, Rational, RawSupport, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::fixtures::main_wide_camera;
use camera_contract::frame_passport::{CaptureColorHints, ColorCorrectionGains, FrameCaptureDetails, StreamPassport};
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::ids::CameraId;
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use camera_core::backend::{BackendEvent, BackendFactory, SessionGeneration};
use camera_core::fake::FakeBackendControl;
use camera_core::request_controls::ExposurePlan;
use camera_source::{
    CameraSource, EndOfMaterial, FrameBuffer, FrameMemory, FrameMemoryLayout, NoticeBoard, PaceOutOfRange,
    PlaybackPace, PlaybackState, PlaybackStatus, PlaybackTransport, SourceDescription, SourceDevice, SourceEvent,
    SourceEventListener, SourceFrames, SourceServices, SourceSettings, SpeedFactor, WarmUpState,
};
use frame_journal::boottime_ns;
use raw_frame_stream::{OfferedFrame, ProducerFrame, RawFrameProducer, ReleaseFences, StreamEpoch};
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;
use shell_contract::sync_fence::GpuWaitFence;
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError, ThermalStatus};
use shell_contract::time_source::{SharedTimeSource, SystemTimeSource};

/// Кадр источника: 128×96, строка RAW10 — 160 байт.
const LAYOUT: FrameMemoryLayout = FrameMemoryLayout {
    width: 128,
    height: 96,
    row_stride_bytes: 160,
    frame_bytes: 160 * 96,
};
const BLACK_LEVEL: u16 = 64;
const WHITE_LEVEL: u16 = 1023;
/// Зелёные и синие ячейки: чуть выше чёрного.
const DIM_LEVEL: u16 = 90;
/// Красные ячейки в буфере номер `i`: `RED_LEVEL + (i % RED_SHADES) × RED_STEP`.
const RED_LEVEL: u16 = 220;
const RED_STEP: u16 = 60;
const RED_SHADES: u32 = 8;
/// Период кадра: 30 к/с.
const FRAME_PERIOD: Duration = Duration::from_millis(33);

/// Подставной живой источник.
pub struct LiveSource {
    /// Бэкенд движка: по нему тест видит, какую камеру и с какими запросами открыло приложение.
    pub control: Arc<FakeBackendControl>,
    notices: NoticeBoard,
    settings: Option<SourceSettings>,
    services: SourceServices,
    transport: Option<Arc<StubTransport>>,
    listener: Mutex<Option<Arc<dyn SourceEventListener>>>,
    stop: Arc<AtomicBool>,
    frames_offered: Arc<AtomicU64>,
    feeder: Mutex<Option<JoinHandle<()>>>,
}

impl LiveSource {
    pub fn new() -> Self {
        Self {
            control: FakeBackendControl::new(),
            notices: NoticeBoard::default(),
            settings: None,
            services: SourceServices::default(),
            transport: None,
            listener: Mutex::default(),
            stop: Arc::default(),
            frames_offered: Arc::default(),
            feeder: Mutex::default(),
        }
    }

    /// Источник, принёсший настройки, с которыми снят материал.
    pub fn with_settings(mut self, settings: SourceSettings) -> Self {
        self.settings = Some(settings);
        self
    }

    /// Источник с датчиком нагрева.
    pub fn with_thermal(mut self) -> Self {
        self.services.thermal = Some(Arc::new(WarmPhone));
        self
    }

    /// Источник с перемоткой и повтором.
    pub fn with_transport(mut self, transport: Arc<StubTransport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Сколько кадров отдано в поток.
    pub fn frames_offered(&self) -> u64 {
        self.frames_offered.load(Ordering::Acquire)
    }

    /// Отдаёт приложению событие материала. `false` — сборка получателя не подключала.
    pub fn emit(&self, event: SourceEvent) -> bool {
        match &*self.listener.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(listener) => {
                listener.deliver(event);
                true
            }
            None => false,
        }
    }
}

impl Drop for LiveSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let feeder = self.feeder.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(feeder) = feeder
            && feeder.join().is_err()
        {
            eprintln!("поток подставной камеры упал");
        }
    }
}

impl CameraSource for LiveSource {
    /// Живая камера идёт по настоящим часам (E94).
    fn time(&self) -> SharedTimeSource {
        SystemTimeSource::shared()
    }

    fn describe(&self) -> SourceDescription {
        SourceDescription {
            kind: "fake_live",
            title: "подставная камера".to_owned(),
            details: vec!["камера движка ← красная мозаика".to_owned()],
        }
    }

    fn device(&self) -> Option<SourceDevice> {
        None
    }

    fn settings(&self) -> Option<SourceSettings> {
        self.settings.clone()
    }

    fn services(&self) -> SourceServices {
        self.services.clone()
    }

    fn backend(&self, frames: SourceFrames) -> BackendFactory {
        let control = Arc::clone(&self.control);
        let stop = Arc::clone(&self.stop);
        let offered = Arc::clone(&self.frames_offered);
        let spawned = thread::Builder::new()
            .name("test-live-camera".to_owned())
            .spawn(move || Sensor::new(frames.primary, frames.memory, control, offered).run(&stop))
            .expect("поток подставной камеры");
        *self.feeder.lock().unwrap_or_else(PoisonError::into_inner) = Some(spawned);
        self.control.factory()
    }

    fn start_events(&self, listener: Arc<dyn SourceEventListener>) {
        *self.listener.lock().unwrap_or_else(PoisonError::into_inner) = Some(listener);
    }

    fn notices(&self) -> NoticeBoard {
        self.notices.clone()
    }

    fn transport(&self) -> Option<Arc<dyn PlaybackTransport>> {
        self.transport
            .as_ref()
            .map(|transport| Arc::clone(transport) as Arc<dyn PlaybackTransport>)
    }
}

/// Транспорт записи, который ничего не играет: запоминает команды и отвечает постоянным положением.
#[derive(Debug, Default)]
pub struct StubTransport {
    commands: Mutex<Vec<TransportCommand>>,
}

/// Команда, дошедшая до транспорта.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransportCommand {
    Restart,
    AtEnd(EndOfMaterial),
    Pause,
    Resume,
    StepStill(u32),
    Speed(f64),
    Unlimited,
    FreezeTime,
    UnfreezeTime,
    StepFrozen,
}

impl StubTransport {
    pub fn commands(&self) -> Vec<TransportCommand> {
        self.commands.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn record(&self, command: TransportCommand) {
        self.commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(command);
    }
}

impl PlaybackTransport for StubTransport {
    fn restart(&self) {
        self.record(TransportCommand::Restart);
    }

    fn set_end_of_material(&self, at_end: EndOfMaterial) {
        self.record(TransportCommand::AtEnd(at_end));
    }

    fn pause(&self) {
        self.record(TransportCommand::Pause);
    }

    fn resume(&self) {
        self.record(TransportCommand::Resume);
    }

    fn step_still(&self, frames: NonZeroU32) {
        self.record(TransportCommand::StepStill(frames.get()));
    }

    fn set_pace(&self, pace: PlaybackPace) -> Result<(), PaceOutOfRange> {
        self.record(match pace {
            PlaybackPace::Speed(speed) => TransportCommand::Speed(speed.value()),
            PlaybackPace::Unlimited => TransportCommand::Unlimited,
        });
        Ok(())
    }

    fn speed_limits(&self) -> RangeInclusive<f64> {
        0.05..=16.0
    }

    fn freeze_time(&self) {
        self.record(TransportCommand::FreezeTime);
    }

    fn unfreeze_time(&self) {
        self.record(TransportCommand::UnfreezeTime);
    }

    fn step_frozen(&self) {
        self.record(TransportCommand::StepFrozen);
    }

    fn status(&self) -> PlaybackStatus {
        PlaybackStatus {
            state: PlaybackState::HoldingLastFrame,
            lap: 3,
            frame: 119,
            frames_total: 120,
            recorded_fps: 30.0,
            delivered_fps: 29.5,
            lag_ms: 4.0,
            warm_up: WarmUpState::Passed,
            at_end: EndOfMaterial::HoldLastFrame,
            paused: false,
            time_frozen: false,
            pace: PlaybackPace::Speed(SpeedFactor::LIFE),
            still_repeats: 4,
        }
    }
}

/// Телефон чуть тёплый.
struct WarmPhone;

impl ThermalSource for WarmPhone {
    fn current_status(&self) -> Result<ThermalStatus, ThermalSourceError> {
        Ok(ThermalStatus::Light)
    }

    fn headroom(&self, _forecast: HeadroomForecast) -> ThermalHeadroom {
        ThermalHeadroom::Measured(0.5)
    }
}

type Pool = Arc<Mutex<VecDeque<Box<dyn FrameBuffer>>>>;

/// Поток-сенсор: пока у бэкенда стоит повторяющийся запрос, раз в период отдаёт кадр и его результат.
struct Sensor {
    producer: RawFrameProducer,
    memory: Arc<dyn FrameMemory>,
    control: Arc<FakeBackendControl>,
    offered: Arc<AtomicU64>,
    pool: Pool,
    /// Сколько буферов уже выделено (часть из них может быть у приложения).
    allocated: u32,
    stream: Option<(SessionGeneration, StreamEpoch)>,
    frame_number: i64,
}

impl Sensor {
    fn new(
        producer: RawFrameProducer,
        memory: Arc<dyn FrameMemory>,
        control: Arc<FakeBackendControl>,
        offered: Arc<AtomicU64>,
    ) -> Self {
        Self {
            producer,
            memory,
            control,
            offered,
            pool: Pool::default(),
            allocated: 0,
            stream: None,
            frame_number: 0,
        }
    }

    fn run(mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Acquire) {
            thread::sleep(FRAME_PERIOD);
            self.tick();
        }
        self.end_stream();
    }

    fn tick(&mut self) {
        let (Some(session), Some(camera)) = (self.control.current_session_generation(), self.control.open_camera())
        else {
            self.end_stream();
            return;
        };
        // Новая сессия — новый поток кадров: так делает бэкенд телефона.
        if self.stream.is_none_or(|(known, _)| known != session) {
            self.end_stream();
            let started = self.producer.begin_stream(Arc::new(passport(camera)));
            // Буферов столько, сколько поток держит по своему плану: так же настоящая камера создаёт reader.
            self.grow_pool(started.pool.reader_max_images());
            self.stream = Some((session, started.epoch));
        }
        let Some((_, epoch)) = self.stream else { return };
        self.offer(session, epoch);
    }

    fn end_stream(&mut self) {
        if let Some((_, epoch)) = self.stream.take() {
            self.producer.end_stream(epoch);
        }
    }

    /// Доводит пул до `size` буферов разной яркости: картинка каждого записана один раз и не переписывается.
    fn grow_pool(&mut self, size: u32) {
        let mut pool = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
        while self.allocated < size {
            let mut buffer = self.memory.allocate(LAYOUT).expect("буфер кадра");
            let shade = u16::try_from(self.allocated % RED_SHADES).expect("мало оттенков");
            write_red_mosaic(buffer.bytes_mut(), RED_LEVEL + RED_STEP * shade);
            buffer.commit().expect("кадр записан");
            pool.push_back(buffer);
            self.allocated += 1;
        }
    }

    fn offer(&mut self, session: SessionGeneration, epoch: StreamEpoch) {
        let Some((_, controls)) = self.control.repeating_request() else {
            return;
        };
        let Some(buffer) = self.pool.lock().unwrap_or_else(PoisonError::into_inner).pop_front() else {
            return;
        };
        let (exposure_time, iso) = match controls.exposure {
            ExposurePlan::Sensor { exposure_time, iso } => (exposure_time.duration(), iso.value()),
            _ => (Duration::from_millis(10), 100),
        };
        let mut three_a =
            ThreeAResultState::unreported(RequestOrigin::Repeating).with_exposure_stamp(controls.exposure_stamp);
        if let Some(ticket) = self.control.repeating_ticket() {
            three_a = three_a.with_request_ticket(ticket);
        }
        self.frame_number += 1;
        let timestamp = SensorTimestamp::from_nanos(i64::try_from(boottime_ns()).unwrap_or(i64::MAX));
        let details = FrameCaptureDetails {
            result: CaptureResultMeta {
                frame_number: FrameNumber(self.frame_number),
                sensor_timestamp: Some(timestamp),
                exposure_time: Some(exposure_time),
                sensitivity_iso: Some(iso),
                reported_frame_duration: None,
                rolling_shutter_skew: None,
                three_a,
            },
            color: neutral_color_hints(),
        };
        let now = Instant::now();
        self.producer.offer_frame(
            epoch,
            OfferedFrame {
                sensor_timestamp: timestamp,
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(PoolFrame {
                    buffer,
                    pool: Arc::clone(&self.pool),
                }),
            },
            now,
        );
        self.producer.offer_capture_result(epoch, details, now);
        self.offered.fetch_add(1, Ordering::AcqRel);
        self.control.send_event(BackendEvent::CaptureCompleted {
            session,
            result: details.result,
        });
    }
}

/// Кадр из пула: вернулся — буфер снова свободен.
struct PoolFrame {
    buffer: Box<dyn FrameBuffer>,
    pool: Pool,
}

// SAFETY: ручка кадра — ручка буфера, которым кадр владеет, поэтому она жива и не меняется до возврата.
unsafe impl ProducerFrame for PoolFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        self.buffer.handle()
    }

    fn return_to_producer(self: Box<Self>, _release: ReleaseFences) {
        self.pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(self.buffer);
    }
}

/// Упакованный RAW10, мозаика BGGR: красные ячейки (нечётная строка, нечётный столбец) — `red`, остальные тусклые.
fn write_red_mosaic(bytes: &mut [u8], red: u16) {
    for row in 0..LAYOUT.height {
        let start = (row * LAYOUT.row_stride_bytes) as usize;
        for group in 0..LAYOUT.width / 4 {
            let mut packed = [0_u8; 5];
            for pixel in 0..4 {
                let is_red = row % 2 == 1 && (group * 4 + pixel) % 2 == 1;
                let level = if is_red { red } else { DIM_LEVEL };
                packed[pixel as usize] = (level >> 2) as u8;
                packed[4] |= ((level & 0b11) as u8) << (2 * pixel);
            }
            let offset = start + group as usize * 5;
            bytes[offset..offset + 5].copy_from_slice(&packed);
        }
    }
}

fn passport(camera: CameraId) -> StreamPassport {
    let size = PixelSize::new(LAYOUT.width, LAYOUT.height);
    let color_calibration = match main_wide_camera().capabilities.raw {
        RawSupport::Supported(info) => info.color_calibration,
        RawSupport::NotSupported => panic!("в образце основной камеры обязан быть RAW"),
    };
    StreamPassport {
        camera,
        raw_format: RawFormat::Raw10,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(size),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [u32::from(BLACK_LEVEL); 4],
            white_level: u32::from(WHITE_LEVEL),
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(30).expect("30 к/с допустимы"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration,
    }
}

/// Нейтральный свет: белая точка и усиления единичные, чтобы красный кадр оставался красным.
fn neutral_color_hints() -> CaptureColorHints {
    let one = Rational {
        numerator: 1000,
        denominator: 1000,
    };
    CaptureColorHints {
        neutral_color_point: Some([one, one, one]),
        color_gains: Some(ColorCorrectionGains([1.0, 1.0, 1.0, 1.0])),
        ..CaptureColorHints::default()
    }
}
