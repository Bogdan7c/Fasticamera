//! Стенд подачи: синтетическая сцена, память кадра в куче, настоящий поток кадров и бэкенд проигрывателя.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    dead_code,
    reason = "общий стенд нескольких наборов тестов: не каждый берёт всё"
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use camera_android::tags::{self, Tag};
use camera_contract::control::{CaptureIntent, ExposureBias};
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::flash::FlashControl;
use camera_contract::ids::CameraId;
use camera_contract::raw_format::RawFormat;
use camera_contract::raw_metadata::{BlobWriter, EntryType};
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::{ReadoutAspect, ResolvedStream, TargetFrameRate};
use camera_core::backend::{
    BackendEvent, BackendEventListener, BackendEventSink, CameraBackend, DeviceGeneration, SessionGeneration,
};
use camera_core::request_controls::{ExposurePlan, FocusPlan, RequestControls};
use camera_source::{CameraSource, FrameMemory, SourceFrames};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig, ViewfinderFrames, ViewfinderPacing, ViewfinderPoll};
use raw_series::scene::synthetic::{
    SyntheticAct, SyntheticInputs, SyntheticScenePlan, SyntheticTruth, write_synthetic_scene_with_inputs,
};
use raw_series::scene::{ConfigPart, SceneId, SceneStream};
use replay_camera::device::VirtualDevicePlan;
use replay_camera::{ReplayConfig, open_scene_source};

mod heap;
pub use heap::HeapMemory;

/// Временная папка теста; удаляется при выходе.
pub struct Root(pub PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        // Ошибку уборки временной папки показать некому, а тест уже решён.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn root(label: &str) -> Root {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("playback-{label}-{}-{number}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("временная папка");
    Root(path)
}

pub fn camera(id: &str) -> CameraId {
    CameraId::new(id).expect("имя камеры")
}

/// Описание камеры, которое принимает настоящий разбор: RAW10 16×8 с заданными фокусным и направлением.
fn description(facing: u8, focal_mm: f32) -> Vec<u8> {
    let mut blob = Vec::new();
    let mut writer = BlobWriter::begin(&mut blob);
    let mut push = |tag: Tag, kind: EntryType, values: Vec<u8>| {
        let count = u32::try_from(values.len() / kind.element_bytes()).expect("мало значений");
        writer.push_entry(tag.code, kind, count, &values).expect("запись");
    };
    let ints = |values: &[i32]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
    let floats = |values: &[f32]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
    let (width, height) = (16, 8);
    push(tags::LENS_FACING, EntryType::Byte, vec![facing]);
    push(tags::HARDWARE_LEVEL, EntryType::Byte, vec![tags::HARDWARE_LEVEL_3]);
    push(
        tags::AVAILABLE_CAPABILITIES,
        EntryType::Byte,
        vec![tags::CAPABILITY_RAW],
    );
    push(
        tags::AF_AVAILABLE_MODES,
        EntryType::Byte,
        vec![tags::AF_MODE_OFF, tags::AF_MODE_AUTO, tags::AF_MODE_CONTINUOUS_PICTURE],
    );
    push(tags::MIN_FOCUS_DISTANCE, EntryType::Float, floats(&[10.0]));
    push(tags::MAX_REGIONS, EntryType::Int32, ints(&[1, 0, 1]));
    push(tags::PIXEL_ARRAY_SIZE, EntryType::Int32, ints(&[width, height]));
    push(tags::ACTIVE_ARRAY_SIZE, EntryType::Int32, ints(&[0, 0, width, height]));
    push(tags::SENSOR_ORIENTATION, EntryType::Int32, ints(&[90]));
    push(tags::PHYSICAL_SIZE, EntryType::Float, floats(&[6.4, 4.8]));
    push(tags::AVAILABLE_FOCAL_LENGTHS, EntryType::Float, floats(&[focal_mm]));
    push(
        tags::STREAM_CONFIGURATIONS,
        EntryType::Int32,
        ints(&[
            tags::IMAGE_FORMAT_RAW10,
            width,
            height,
            tags::STREAM_CONFIGURATION_OUTPUT,
        ]),
    );
    push(
        tags::MIN_FRAME_DURATIONS,
        EntryType::Int64,
        [
            i64::from(tags::IMAGE_FORMAT_RAW10),
            i64::from(width),
            i64::from(height),
            16_666_667,
        ]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect(),
    );
    push(tags::COLOR_FILTER_ARRANGEMENT, EntryType::Byte, vec![tags::CFA_RGGB]);
    push(tags::BLACK_LEVEL_PATTERN, EntryType::Int32, ints(&[64; 4]));
    push(tags::WHITE_LEVEL, EntryType::Int32, ints(&[1023]));
    writer.finish();
    blob
}

/// Сценарий «кадры подряд одной камерой».
pub fn plain(frames: u32) -> Vec<SyntheticAct> {
    vec![SyntheticAct::Frames(frames)]
}

/// Записанная сцена и то, что в ней лежит.
pub struct Scene {
    pub root: Root,
    pub truth: SyntheticTruth,
}

impl Scene {
    pub fn directory(&self) -> PathBuf {
        self.root.0.join("scene")
    }
}

/// Пишет сцену по действиям: камера 2 с начала, описания камер 1–4 (у 4 записи нет), полные ответы камеры.
pub fn scene(label: &str, acts: Vec<SyntheticAct>) -> Scene {
    scene_with(label, |plan| plan.acts = acts)
}

/// То же с любой правкой плана синтетической сцены.
pub fn scene_with(label: &str, adjust: impl FnOnce(&mut SyntheticScenePlan)) -> Scene {
    let root = root(label);
    let mut plan = SyntheticScenePlan::plain(SceneId::new(label).expect("имя сцены"), 0);
    adjust(&mut plan);
    plan.content.camera_descriptions = false;
    plan.content.raw_results = true;
    let inputs = SyntheticInputs {
        camera_descriptions: vec![
            ("1", description(tags::LENS_FACING_FRONT, 3.0)),
            ("2", description(tags::LENS_FACING_BACK, 5.5)),
            ("3", description(tags::LENS_FACING_BACK, 2.2)),
            ("4", description(tags::LENS_FACING_BACK, 12.0)),
        ],
        configs: vec![(
            ConfigPart::LaunchConfig,
            r#"{"device":{"make":"OnePlus","model":"CPH2447"}}"#.to_owned(),
        )],
        journal: None,
    };
    let truth = write_synthetic_scene_with_inputs(&root.0.join("scene"), &plan, &inputs).expect("сцена пишется");
    Scene { root, truth }
}

/// Что сделать посреди подачи кадра (на потоке подачи).
type MidDelivery = Box<dyn FnOnce() + Send>;

/// События бэкенда по порядку.
#[derive(Default)]
pub struct Events {
    log: Mutex<Vec<BackendEvent>>,
    on_next_capture: Mutex<Option<MidDelivery>>,
}

impl BackendEventListener for Events {
    fn deliver(&self, event: BackendEvent) {
        if matches!(event, BackendEvent::CaptureCompleted { .. }) {
            let action = self
                .on_next_capture
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(action) = action {
                action();
            }
        }
        self.log.lock().unwrap_or_else(PoisonError::into_inner).push(event);
    }
}

impl Events {
    pub fn all(&self) -> Vec<BackendEvent> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Выполнит `action` внутри подачи следующего кадра: ответ камеры приходит, когда кадр уже отдан потоку, а
    /// подача ещё не закончена. Так гонка «команда посреди кадра» повторяется без случайности.
    pub fn on_next_capture(&self, action: impl FnOnce() + Send + 'static) {
        *self.on_next_capture.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(action));
    }
}

/// Настройки быстрого прогона: без задержки доставки.
pub fn config(journal: &Path) -> ReplayConfig {
    let mut config = ReplayConfig::new(journal);
    config.delivery_delay = Duration::from_millis(1);
    config.at_end = camera_source::EndOfMaterial::HoldLastFrame;
    config
}

/// Поток кадров, отдающий потребителю каждый кадр.
pub fn every_frame_stream() -> RawFrameStream {
    let stream = RawFrameStream::new(RawFrameStreamConfig::default());
    stream.set_viewfinder_pacing(ViewfinderPacing::EveryFrame);
    stream
}

/// Кадр, дошедший до потребителя.
#[derive(Debug, Clone)]
pub struct Seen {
    pub camera: String,
    pub bytes: Vec<u8>,
    pub timestamp_ns: i64,
    pub details: Option<camera_contract::frame_passport::FrameCaptureDetails>,
    pub loss: raw_frame_stream::CameraLossBeforeFrame,
    pub full_result: Option<Vec<u8>>,
    /// Паспорт потока: новый поток — новый `Arc`.
    pub stream: usize,
}

/// Забирает следующий кадр видоискателя и сразу возвращает его без видеокарты.
pub fn take(viewfinder: &ViewfinderFrames) -> Option<Seen> {
    let ViewfinderPoll::NewFrame(lease) = viewfinder.poll_for_vsync(Instant::now()) else {
        return None;
    };
    let seen = seen(&lease);
    lease.release_unused();
    Some(seen)
}

pub fn seen(lease: &raw_frame_stream::RawFrameLease) -> Seen {
    let passport = lease.passport();
    let size = passport.stream.buffer_size;
    // Раскладка синтетического кадра: упакованный RAW10 и четыре байта набивки в строке.
    let length = usize::try_from((size.width / 4 * 5 + 4) * size.height).expect("мал");
    let pointer = lease.hardware_buffer().as_ptr().cast::<u8>();
    // SAFETY: в стенде «буфер» — сами байты кадра длиной `length`, и лизинг держит их живыми.
    let bytes = unsafe { std::slice::from_raw_parts(pointer.as_ptr(), length) }.to_vec();
    Seen {
        camera: passport.stream.camera.to_string(),
        bytes,
        timestamp_ns: passport.sensor_timestamp.as_nanos(),
        details: passport.capture.details().copied(),
        loss: lease.camera_loss_before(),
        full_result: lease.full_capture_result().map(|handle| {
            let mut blob = Vec::new();
            handle.write_blob(&mut blob);
            blob
        }),
        stream: Arc::as_ptr(&passport.stream) as usize,
    }
}

/// Ждёт, пока `ready` не даст значение.
pub fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_micros(500));
    }
}

/// Забирает ровно `count` кадров.
pub fn frames(viewfinder: &ViewfinderFrames, count: usize) -> Vec<Seen> {
    (0..count)
        .map(|number| wait_for(&format!("кадр {number} из {count}"), || take(viewfinder)))
        .collect()
}

/// Бэкенд проигрывателя с настоящими потоками кадров.
pub struct Rig {
    pub backend: Box<dyn CameraBackend>,
    pub source: Arc<dyn CameraSource>,
    pub primary: RawFrameStream,
    pub secondary: RawFrameStream,
    pub events: Arc<Events>,
    pub memory: Arc<HeapMemory>,
    pub journal: PathBuf,
    generation: u64,
    ticket: u64,
}

impl Rig {
    pub fn new(scene: &Scene) -> Self {
        let journal = scene.root.0.join("replay.jsonl");
        let config = config(&journal);
        Self::with(&VirtualDevicePlan::single(scene.directory()), config)
    }

    pub fn with(plan: &VirtualDevicePlan, config: ReplayConfig) -> Self {
        let journal = config.run_journal_path.clone();
        let source = open_scene_source(plan, config).expect("сцена открывается");
        Self::over(source, journal)
    }

    /// Бэкенд поверх уже открытого источника: пошаговым тестам нужен источник до запуска «приложения».
    pub fn over(source: Arc<dyn CameraSource>, journal: PathBuf) -> Self {
        let primary = every_frame_stream();
        let secondary = every_frame_stream();
        let events = Arc::new(Events::default());
        let memory = Arc::new(HeapMemory::default());
        let factory = source.backend(SourceFrames {
            primary: primary.producer(),
            secondary: secondary.producer(),
            memory: Arc::clone(&memory) as Arc<dyn FrameMemory>,
        });
        let backend = factory(BackendEventSink::new(
            Arc::clone(&events) as Arc<dyn BackendEventListener>
        ))
        .expect("бэкенд");
        Self {
            backend,
            source,
            primary,
            secondary,
            events,
            memory,
            journal,
            generation: 0,
            ticket: 0,
        }
    }

    pub fn next_generation(&mut self) -> SessionGeneration {
        self.generation += 1;
        SessionGeneration(self.generation)
    }

    pub fn next_ticket(&mut self) -> RequestTicket {
        self.ticket += 1;
        RequestTicket::from_raw(self.ticket)
    }

    /// Открывает камеру и настраивает сессию на записанный режим.
    pub fn configure(&mut self, id: &str) -> SessionGeneration {
        self.backend
            .open_device(&camera(id), DeviceGeneration(1))
            .expect("камера открывается");
        let generation = self.next_generation();
        self.backend
            .configure_session(&stream(id, 60), generation)
            .expect("сессия настраивается");
        generation
    }

    pub fn request(&mut self, controls: &RequestControls) {
        let ticket = self.next_ticket();
        self.backend
            .set_repeating_request(CaptureIntent::Preview, controls, ticket)
            .expect("запрос принят");
    }

    /// Открыть, настроить и пустить кадры.
    pub fn start(&mut self, id: &str) -> SessionGeneration {
        let generation = self.configure(id);
        self.request(&auto_controls());
        generation
    }

    /// Строки журнала прогона. Бэкенд должен быть уже сброшен — тогда журнал дописан.
    pub fn finish(self) -> Vec<serde_json::Value> {
        let Self { backend, journal, .. } = self;
        drop(backend);
        read_journal(&journal)
    }
}

pub fn read_journal(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .expect("журнал прогона есть")
        .lines()
        .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
        .collect()
}

pub fn lines<'a>(journal: &'a [serde_json::Value], kind: &str) -> Vec<&'a serde_json::Value> {
    journal.iter().filter(|line| line["kind"] == kind).collect()
}

pub fn stream(id: &str, fps: u32) -> ResolvedStream {
    ResolvedStream {
        camera: camera(id),
        raw_format: RawFormat::Raw10,
        buffer_size: camera_contract::geometry::PixelSize::new(16, 8),
        readout: ReadoutAspect::FourByThree,
        frame_rate: TargetFrameRate::new(fps).expect("частота"),
    }
}

/// Запрос автоматики: то, что движок шлёт без участия человека.
pub fn auto_controls() -> RequestControls {
    RequestControls {
        exposure: ExposurePlan::VendorAuto {
            compensation_steps: 0,
            lock: camera_contract::three_a::AeAfLock::Unlocked,
            region: None,
        },
        focus: FocusPlan::Continuous { region: None },
        flash: FlashControl::Off,
        exposure_stamp: ExposureStamp::FromTarget {
            compensation: ExposureBias::NONE,
        },
        optical_stabilization: camera_contract::control::OpticalStabilizationControl::On,
    }
}

/// Записанные кадры потока основной камеры.
pub fn recorded(truth: &SyntheticTruth, stream: SceneStream) -> Vec<raw_series::scene::synthetic::SyntheticFrame> {
    truth.frames_of(stream).into_iter().cloned().collect()
}
