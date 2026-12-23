//! Стенд службы сцены: настоящий рекордер, настоящий журнал, подставные камера и рендер.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use fasticamera::flight_recorder::{
    FlightRecorder, FlightRecorderLink, FlightRecorderSection, RecorderIdentity, RecordingJournal,
};
use fasticamera::scene_recording::{
    RawSceneSection, SceneCatalog, SceneClosingLog, SceneEnd, ScenePlatform, SceneRecordingService,
    SceneRecordingWiring, SceneStartRequest, SceneWhite, SecondCamera, StartRefusal, WarmUpSection,
};
use frame_journal::{AppInfo, DeviceInfo};
use raw_series::SeriesOrigin;
use raw_series_recorder::{FileFramesStorage, ScenePorts, StopReason};
use render_loop::reference_frames::ReferenceExchange;
use settings_contract::{DebugSettings, RawSceneSwitch};

use super::common::{
    CameraSide, CoolPhone, FakeDescriptions, FakeFreeSpace, FixedBoottimeTime, FixedDate, TestDir, test_config,
};
use super::scene_fakes::{
    FakeAudio, FakeConfig, FakeDenoiseMemory, FakeRender, FakeStreams, FakeWhite, NoSensors, RecordingCopy,
    scenes_root, wait_until,
};

/// Открыта ли камера стенда. Пока закрыта, кадров нет — как на телефоне между концом старого потока и началом нового.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CameraDoor {
    Open,
    Closed,
}

/// Камера, которая сама отдаёт кадры в фоне, пока жив стенд (как настоящая).
pub struct Feeder {
    stop: Arc<AtomicBool>,
    /// Замок держится на каждый кадр: закрытие камеры не попадает посреди него.
    door: Arc<Mutex<CameraDoor>>,
    thread: Option<JoinHandle<()>>,
}

impl Feeder {
    pub fn start(camera: Arc<CameraSide>, period: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let door = Arc::new(Mutex::new(CameraDoor::Open));
        let camera_door = Arc::clone(&door);
        let thread = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                {
                    let door = camera_door.lock().expect("дверь камеры");
                    if *door == CameraDoor::Open {
                        camera.offer_next_frame();
                    }
                }
                std::thread::sleep(period);
            }
        });
        Self {
            stop,
            door,
            thread: Some(thread),
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().expect("поток камеры не упал");
        }
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Откуда стенд берёт журнал сцены.
pub enum JournalMode {
    /// Настоящий журнал, включённый тумблером «RAW Scene» (а не тумблером журнала).
    EnabledByRawSceneToggle,
    Off,
}

/// Всё, что окружает службу сцены: камера, подделки платформы, каталог и журнал.
pub struct ScenePlatformParts {
    /// Обмен эталонов, который служба сцены открывает на сцену (рендера в стенде нет).
    pub reference: render_loop::reference_frames::SharedReferenceExchange,
    pub camera: Arc<CameraSide>,
    pub streams: Arc<FakeStreams>,
    /// Память шумодава, которую стенд называет службе для расчёта разгона.
    pub denoise_memory: Arc<FakeDenoiseMemory>,
    pub render: Arc<FakeRender>,
    pub copy: Arc<RecordingCopy>,
    pub audio: Arc<FakeAudio>,
    pub white: Arc<FakeWhite>,
    pub free_space: Arc<AtomicU64>,
    pub catalog: SceneCatalog,
    /// Ящик итогов закрытия: тот же, что у службы (сценарий читает его через `CameraScreenService`).
    pub closings: SceneClosingLog,
    pub root: TestDir,
    feeder: Feeder,
    _journal_owner: Option<(FlightRecorder, FlightRecorderLink, TestDir)>,
}

impl ScenePlatformParts {
    /// Собирает платформу и службу сцены над ней. Камера сразу начинает отдавать кадры.
    pub fn assemble(
        label: &str,
        journal_mode: JournalMode,
        adjust: impl FnOnce(&mut RawSceneSection),
    ) -> (Self, SceneRecordingService) {
        Self::assemble_with_config(label, journal_mode, adjust, Arc::new(FakeConfig))
    }

    /// То же, но с заданным источником частей конфигурации сцены (например, боевыми поставщиками приложения).
    pub fn assemble_with_config(
        label: &str,
        journal_mode: JournalMode,
        adjust: impl FnOnce(&mut RawSceneSection),
        scene_config: Arc<dyn fasticamera::scene_recording::SceneConfigSource>,
    ) -> (Self, SceneRecordingService) {
        let mut config = RawSceneSection {
            recorder: test_config(),
            boundary_margin_frames: 6,
            boundary_attempts: 3,
            boundary_answer_timeout_ms: 400,
            render_poll_ms: 1,
            readiness_refresh_ms: 50,
            // Разгон стенда короткий: минимум 100 мс (как был константой), память шумодава в 1 кадр его не растягивает.
            warm_up: WarmUpSection {
                min_ms: 100,
                denoise_margin_frames: 0,
            },
            ..RawSceneSection::default()
        };
        adjust(&mut config);
        config.validate().expect("конфиг стенда верен");
        let root = TestDir::new(label);
        let plan = config.recorder.queue_plan();
        let camera = Arc::new(CameraSide::new("2", 1, 0, 60, plan));
        let streams = FakeStreams::new(Arc::clone(&camera));
        let denoise_memory = FakeDenoiseMemory::new();
        let render = FakeRender::new();
        let copy = Arc::new(RecordingCopy::default());
        let audio = FakeAudio::new(false);
        let white = Arc::new(FakeWhite(Mutex::new(Some(SceneWhite::from_status(
            &camera_core::white::WhiteStatus::initial(),
        )))));
        let free_space = Arc::new(AtomicU64::new(10 * 1024 * 1024 * 1024));
        let platform = ScenePlatform {
            streams: streams.clone(),
            recorder_ports: ScenePorts {
                free_space: Arc::new(FakeFreeSpace(Arc::clone(&free_space))),
                time: Arc::new(FixedBoottimeTime),
                date: Arc::new(FixedDate),
                frames_storage: Arc::new(FileFramesStorage),
                stream_loss: Arc::new(camera.stream.clone()),
                thermal: Arc::new(CoolPhone),
                camera_descriptions: Arc::new(FakeDescriptions::default()),
            },
            sensors: Arc::new(NoSensors),
            audio: audio.clone(),
            full_result_copy: copy.clone(),
            config: scene_config,
            denoise_memory: denoise_memory.clone(),
        };
        let catalog = SceneCatalog::new(scenes_root(root.path()));
        let closings = SceneClosingLog::default();
        let (journal, journal_owner) = match journal_mode {
            JournalMode::Off => (RecordingJournal::off(), None),
            JournalMode::EnabledByRawSceneToggle => {
                let (journal, owner) = raw_scene_journal(root.path());
                (journal, Some(owner))
            }
        };
        let reference = ReferenceExchange::shared();
        let service = SceneRecordingService::new(
            SceneRecordingWiring {
                reference_capture: Some(Arc::clone(&reference)),
                config,
                platform,
                catalog: catalog.clone(),
                stream_port: None,
                closings: closings.clone(),
            },
            render.clone(),
            white.clone(),
            journal,
        );
        let feeder = Feeder::start(Arc::clone(&camera), Duration::from_millis(3));
        let parts = Self {
            reference,
            camera,
            streams,
            denoise_memory,
            render,
            copy,
            audio,
            white,
            free_space,
            catalog,
            closings,
            root,
            feeder,
            _journal_owner: journal_owner,
        };
        (parts, service)
    }

    /// Связь с журналом стенда (если он включён): её отдают исполнителям, которые пишут в тот же журнал.
    pub fn journal_link(&self) -> Option<FlightRecorderLink> {
        self._journal_owner.as_ref().map(|(_, link, _)| link.clone())
    }

    /// Каталоги сцен на накопителе по имени.
    pub fn scene_directories(&self) -> Vec<PathBuf> {
        let root = scenes_root(self.root.path());
        let mut directories: Vec<PathBuf> = std::fs::read_dir(&root)
            .map(|entries| entries.filter_map(Result::ok).map(|entry| entry.path()).collect())
            .unwrap_or_default();
        directories.sort();
        directories
    }

    /// Поток камеры кончился, и нового пока нет: кадры не идут.
    pub fn close_camera(&self) {
        let mut door = self.feeder.door.lock().expect("дверь камеры");
        *door = CameraDoor::Closed;
        self.camera.end_stream();
    }

    /// Камера `name` начала новый поток, кадры снова идут.
    pub fn open_camera(&self, name: &str) {
        let mut door = self.feeder.door.lock().expect("дверь камеры");
        self.camera.restart_stream(name);
        *door = CameraDoor::Open;
    }

    /// Камера перестаёт отдавать кадры (стенд закрывается).
    pub fn stop_camera(&mut self) {
        self.feeder.stop();
    }
}

/// Стенд службы сцены без экрана: платформа плюс сама служба.
pub struct Harness {
    pub parts: ScenePlatformParts,
    pub service: SceneRecordingService,
}

impl std::ops::Deref for Harness {
    type Target = ScenePlatformParts;
    fn deref(&self) -> &Self::Target {
        &self.parts
    }
}

impl std::ops::DerefMut for Harness {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.parts
    }
}

impl Harness {
    pub fn new(label: &str) -> Self {
        Self::with(label, JournalMode::EnabledByRawSceneToggle, |_| {})
    }

    pub fn with(label: &str, journal_mode: JournalMode, adjust: impl FnOnce(&mut RawSceneSection)) -> Self {
        let (parts, service) = ScenePlatformParts::assemble(label, journal_mode, adjust);
        Self { parts, service }
    }

    /// Нажатие записи (сцена от затвора, одна камера).
    pub fn start(&mut self) -> Result<(), StartRefusal> {
        self.service.start(&SceneStartRequest {
            origin: SeriesOrigin::Shutter,
            second_camera: SecondCamera::Skip,
            reference_frames: raw_series_recorder::ReferenceTrackRequest::Off,
        })
    }

    pub fn start_ok(&mut self) {
        self.start().expect("сцена началась");
    }

    /// Опрашивает службу, пока не наберётся хотя бы `frames` записанных кадров (по счётчику хаба камеры) и не кончится
    /// разгон.
    pub fn record_until_useful(&mut self) {
        wait_until("кончился разгон сцены", || {
            let _ = self.service.poll();
            matches!(
                self.service.facts().map(|facts| facts.phase),
                Some(camera_screen::RawScenePhase::Recording)
            )
        });
    }

    pub fn stop_by_user(&mut self) -> SceneEnd {
        self.service.stop(StopReason::ByUser).expect("сцена шла")
    }
}

/// Настоящий журнал, который включает ТОЛЬКО тумблер «RAW Scene» (журнал-тумблер выключен): так проверяется, что
/// сцена открывает журнал сама (FR43).
fn raw_scene_journal(base: &Path) -> (RecordingJournal, (FlightRecorder, FlightRecorderLink, TestDir)) {
    let journals_root = TestDir::new_in(base, "journals");
    let launch = FlightRecorderSection {
        directory: Some(journals_root.path().to_string_lossy().into_owned()),
        ..FlightRecorderSection::default()
    }
    .validate()
    .expect("секция журнала верна");
    let recorder = FlightRecorder::start(
        &launch,
        RecorderIdentity {
            app: AppInfo {
                version: "scene-e2e".to_owned(),
                build_type: "debug".to_owned(),
            },
            device: DeviceInfo {
                model: "scene-phone".to_owned(),
            },
            build_revision: Some("e2e-revision-0123".to_owned()),
            simulator: None,
        },
    );
    let link = recorder.link().clone();
    let settings = DebugSettings {
        raw_scene: RawSceneSwitch::On,
        ..DebugSettings::default()
    };
    link.post_debug_settings(settings);
    assert!(
        link.wait_until_idle(Duration::from_secs(10)),
        "журнал применил тумблер сцены"
    );
    (link.recording_journal(), (recorder, link, journals_root))
}

pub static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
