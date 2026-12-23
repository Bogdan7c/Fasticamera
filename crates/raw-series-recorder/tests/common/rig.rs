//! Стенд сцены: одна или две подставные камеры, настоящий рекордер, настоящий журнал и читатель сцены.
//!
//! Всё, кроме «железа» (буфер камеры, накопитель, часы, место), настоящее: хаб кадров, очередь, лизинги, потоки
//! рекордера, писатель и читатель формата, журнал.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::frame_passport::FrameSequence;
use raw_series::scene::{
    ConfigPart, JournalAtClosing, SceneEnding, SceneId, SceneReader, SceneStream, SceneSummary, verify_scene,
};
use raw_series::{FrameIndex, RecordingEnvironment, SeriesOrigin};
use raw_series_recorder::{
    ConfigSnapshot, FileFramesStorage, FramesStoragePort, PrepareRefusal, PreparedScene, RecorderRunReport,
    ReferenceTrackRequest, SceneParts, ScenePorts, SceneRecorderConfig, SensorFeed, StopReason, StreamInput, prepare,
};
use serde_json::Value;
use shell_contract::time_source::SharedTimeSource;

use super::camera_side::{CameraSide, WAIT};
use super::journal::TestJournal;
use super::ports::{CoolPhone, FakeDescriptions, FakeFreeSpace, FixedBoottimeTime, FixedDate, TestDir};

/// Камера основного потока и вторая (по желанию).
pub const MAIN_CAMERA: &str = "2";
pub const SECONDARY_CAMERA: &str = "3";

/// Настройки рекордера для тестов: короткие сроки, мало места под запас, быстрый разгон.
pub fn test_config() -> SceneRecorderConfig {
    SceneRecorderConfig {
        wait_tick_ms: 5,
        first_frame_timeout_ms: 1_500,
        frame_stall_timeout_ms: 600,
        stream_resume_timeout_ms: 600,
        queue_depth: 4.try_into().expect("4 > 0"),
        staging_cells: 4.try_into().expect("4 > 0"),
        staging_wait_timeout_ms: 3_000,
        scene_limit_bytes: 1024 * 1024 * 1024,
        segment_limit_bytes: 512 * 1024 * 1024,
        free_space_reserve_bytes: 1_000,
        min_useful_ms: 50,
        warm_up_ms: 100,
        gate_hold_limit_frames: 3,
        sensor_poll_ms: 5,
        sensor_lead_ms: 30,
        audio_queue_blocks: 8.try_into().expect("8 > 0"),
        ..SceneRecorderConfig::default()
    }
}

pub struct RigOptions {
    pub config: SceneRecorderConfig,
    pub free_space_bytes: u64,
    pub storage: Arc<dyn FramesStoragePort>,
    pub with_secondary_camera: bool,
    pub frame_rate: u32,
    /// Где лежат сцены; `None` — во временном каталоге системы (бывает `tmpfs`, где `O_DIRECT` ничего не проверяет).
    pub base_directory: Option<std::path::PathBuf>,
    /// Часы рекордера: тесты сроков подставляют ручные.
    pub time: SharedTimeSource,
}

impl Default for RigOptions {
    fn default() -> Self {
        Self {
            config: test_config(),
            free_space_bytes: 10 * 1024 * 1024 * 1024,
            storage: Arc::new(FileFramesStorage),
            with_secondary_camera: false,
            frame_rate: 60,
            base_directory: None,
            time: Arc::new(FixedBoottimeTime),
        }
    }
}

/// Что приложение даёт сцене сверх кадров.
#[derive(Default)]
pub struct SceneSetup {
    pub sensors: Vec<SensorFeed>,
    pub config_snapshots: Vec<ConfigSnapshot>,
    /// Камеры, которые во время подготовки молчат (кадров не присылают).
    pub silent_streams: Vec<SceneStream>,
    pub stream_layout: StreamLayout,
    /// Просит ли приложение дорожку кадров-эталонов.
    pub reference_frames: ReferenceTrackRequest,
}

/// Какие потоки приложение называет в запросе (кроме нормального: что есть у rig).
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum StreamLayout {
    #[default]
    AsRigHas,
    /// Только вторичный поток: основного нет.
    WithoutMain,
    /// Основной поток назван дважды.
    MainTwice,
}

pub struct SceneRig {
    pub main: CameraSide,
    pub secondary: Option<CameraSide>,
    pub config: SceneRecorderConfig,
    pub root: TestDir,
    pub free_space: Arc<AtomicU64>,
    pub descriptions: Arc<FakeDescriptions>,
    storage: Arc<dyn FramesStoragePort>,
    time: SharedTimeSource,
}

/// Идущая сцена вместе с её журналом.
pub struct SceneRun {
    pub scene: PreparedScene,
    pub journal: TestJournal,
    pub directory: PathBuf,
    pub name: String,
}

/// Закрытая сцена: итог, причина, журнал и читатель.
pub struct FinishedScene {
    pub summary: SceneSummary,
    /// Цена стадий и счёт датчиков, снятые с остановленной сцены до записи итога.
    pub run_report: RecorderRunReport,
    pub ending: SceneEnding,
    pub journal_lines: Vec<Value>,
    pub directory: PathBuf,
}

impl SceneRig {
    pub fn new(label: &str) -> Self {
        Self::with_options(label, RigOptions::default())
    }

    pub fn with_options(label: &str, options: RigOptions) -> Self {
        let plan = options.config.queue_plan();
        let main = CameraSide::new(MAIN_CAMERA, 1, 0, options.frame_rate, plan);
        let secondary = options
            .with_secondary_camera
            .then(|| CameraSide::new(SECONDARY_CAMERA, 99, 1_000_000, options.frame_rate, plan));
        Self {
            main,
            secondary,
            config: options.config,
            root: match &options.base_directory {
                Some(base) => TestDir::new_in(base, label),
                None => TestDir::new(label),
            },
            free_space: Arc::new(AtomicU64::new(options.free_space_bytes)),
            descriptions: Arc::new(FakeDescriptions::default()),
            storage: options.storage,
            time: options.time,
        }
    }

    pub fn ports(&self) -> ScenePorts {
        ScenePorts {
            free_space: Arc::new(FakeFreeSpace(Arc::clone(&self.free_space))),
            time: Arc::clone(&self.time),
            date: Arc::new(FixedDate),
            frames_storage: Arc::clone(&self.storage),
            stream_loss: Arc::new(self.main.stream.clone()),
            thermal: Arc::new(CoolPhone),
            camera_descriptions: self.descriptions.clone(),
        }
    }

    /// Готовит сцену: пока `prepare` ждёт первые кадры, камеры отдают кадры.
    pub fn prepare(&self, name: &str, setup: SceneSetup) -> Result<SceneRun, PrepareRefusal> {
        let directory = self.root.path().join(name);
        std::fs::create_dir_all(&directory).expect("каталог сцены");
        let journal = TestJournal::start(name, &directory);
        let main_input = |side: &CameraSide, stream: SceneStream| StreamInput {
            stream,
            frames: side.take_lossless(),
            frame_bytes: side.frame_bytes_port(),
        };
        let mut streams = Vec::new();
        if setup.stream_layout != StreamLayout::WithoutMain {
            streams.push(main_input(&self.main, SceneStream::Main));
        }
        if setup.stream_layout == StreamLayout::MainTwice {
            streams.push(main_input(&self.main, SceneStream::Main));
        }
        if let Some(secondary) = &self.secondary {
            streams.push(main_input(secondary, SceneStream::Secondary));
        }
        let parts = SceneParts {
            reference_frames: setup.reference_frames,
            scene_id: SceneId::new(name).expect("номер сцены"),
            directory: directory.clone(),
            origin: SeriesOrigin::Scenario {
                name: "test".to_owned(),
            },
            environment: RecordingEnvironment {
                app_build: "test".to_owned(),
                device: "fake".to_owned(),
            },
            build_revision: None,
            config: self.config.clone(),
            streams,
            sensors: setup.sensors,
            config_snapshots: setup.config_snapshots,
            journal: journal.sink(),
        };
        let ports = self.ports();
        let scene = std::thread::scope(|scope| {
            let preparing = scope.spawn(|| prepare(parts, &ports));
            while !preparing.is_finished() {
                if !setup.silent_streams.contains(&SceneStream::Main) {
                    self.main.offer_next_frame();
                }
                if let Some(secondary) = self
                    .secondary
                    .as_ref()
                    .filter(|_| !setup.silent_streams.contains(&SceneStream::Secondary))
                {
                    secondary.offer_next_frame();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            preparing.join().expect("поток prepare не упал")
        })?;
        Ok(SceneRun {
            scene,
            journal,
            directory,
            name: name.to_owned(),
        })
    }

    pub fn prepare_ok(&self, name: &str) -> SceneRun {
        self.prepare(name, SceneSetup::default()).expect("сцена готовится")
    }

    /// Номер кадра, который основная камера отдаст следующим.
    pub fn next_main_sequence(&self) -> u64 {
        self.main.offered.load(Ordering::SeqCst)
    }

    /// Граница как у приложения: S = следующий кадр + запас; предложить и подтвердить.
    pub fn start_recording(&self, run: &SceneRun, lead_frames: u64) -> FrameSequence {
        let boundary = FrameSequence(self.next_main_sequence() + lead_frames);
        run.scene.propose_gate(boundary).expect("граница впереди");
        run.scene.confirm_gate(boundary).expect("граница подтверждена");
        boundary
    }

    /// Останавливает сцену, закрывает журнал и пишет итог: полный путь закрытия в два шага.
    pub fn stop_and_finish(&self, run: SceneRun, reason: StopReason) -> FinishedScene {
        let SceneRun {
            scene,
            journal,
            directory,
            name,
        } = run;
        let stopped = scene.stop(reason).expect("сцена останавливается");
        let ending = stopped.ending().clone();
        let run_report = stopped.run_report().clone();
        let journal_lines = journal.finish();
        let file_name = journal
            .path()
            .file_name()
            .and_then(|file| file.to_str())
            .expect("имя файла журнала")
            .to_owned();
        let summary = stopped
            .finish(JournalAtClosing::InSceneDirectory { file_name })
            .expect("итог сцены записан");
        assert_eq!(summary.scene_id.as_str(), name);
        FinishedScene {
            summary,
            run_report,
            ending,
            journal_lines,
            directory,
        }
    }

    /// Ждёт, пока рекордер сам закончит сцену (потеря, предел, накопитель), и возвращает причину.
    pub fn wait_for_self_ending(&self, run: &SceneRun) -> SceneEnding {
        super::camera_side::wait_for("рекордер сам закончил сцену", || {
            run.scene.snapshot().ending.is_some()
        });
        run.scene.snapshot().ending.expect("конец назначен")
    }

    pub fn assert_no_leaked_leases(&self) {
        self.main.assert_no_leaked_leases();
        if let Some(secondary) = &self.secondary {
            secondary.assert_no_leaked_leases();
        }
    }
}

impl FinishedScene {
    pub fn reader(&self) -> SceneReader {
        SceneReader::open(&self.directory).expect("сцена читается")
    }

    /// Сцена проходит полную проверку формата без находок.
    pub fn assert_verifies(&self) {
        let report = verify_scene(&self.directory).expect("сцена проверяется");
        assert!(report.is_usable(), "проверка сцены нашла: {:?}", report.problems);
    }
}

/// Номера кадров камеры (`FrameSequence`) всех кадров потока сцены по порядку.
pub fn recorded_sequences(reader: &mut SceneReader, stream: SceneStream) -> Vec<u64> {
    let count = reader.frame_count(stream).expect("число кадров");
    (0..count)
        .map(|index| {
            reader
                .frame(stream, FrameIndex(index))
                .expect("кадр читается")
                .passport
                .sequence
                .0
        })
        .collect()
}

/// Байты записанного кадра (весь буфер).
pub fn recorded_bytes(reader: &mut SceneReader, stream: SceneStream, index: u64) -> Vec<u8> {
    let frame = reader.frame(stream, FrameIndex(index)).expect("кадр читается");
    let mut bytes = vec![0; usize::try_from(frame.bytes.length()).expect("длина влезает")];
    frame.bytes.read_into(&mut bytes).expect("байты читаются");
    bytes
}

/// Часть настроек для сохранения в сцену.
pub fn white_snapshot() -> ConfigSnapshot {
    ConfigSnapshot {
        part: ConfigPart::White,
        json_text: r#"{"kelvin":5200}"#.to_owned(),
    }
}

pub const WAIT_LIMIT: Duration = WAIT;
