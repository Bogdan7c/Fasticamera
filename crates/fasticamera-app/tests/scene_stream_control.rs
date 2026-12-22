//! Управление потоками кадров сцены на настоящем хабе кадров (sim-04, P7b): тумблер «RAW Scene» → флаг чтения
//! процессором, очередь рекордера, перезапуск потока. Подставлены только камера (кадры) и движок камеры (перезапуск,
//! который честно делает `begin_stream` с новым решением, как делает настоящая сессия).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]
#![allow(
    dead_code,
    unused_imports,
    reason = "стенд рекордера общий: каждый файл берёт свою часть"
)]

#[path = "../../raw-series-recorder/tests/common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use camera_contract::frame_passport::FrameSequence;
use fasticamera::scene_platform::{
    EnsureOutcome, RawSceneStreamPort, ReconcileOutcome, RestartRequest, SceneStreamControl, SceneStreamSettings,
    StreamRestarter,
};
use fasticamera::scene_recording::{SceneStreamSource, StreamAvailability, StreamHandoverRefusal};
use raw_frame_stream::{CpuRead, LosslessQueuePlan, RawFrameStream, RawFrameStreamConfig, StreamStart};
use raw_series::scene::SceneStream;
use raw_series_recorder::SceneRecorderConfig;
use settings_contract::RawSceneSwitch;

use common::CameraSide;
use shell_contract::time_source::SystemTimeSource;

fn plan() -> LosslessQueuePlan {
    SceneRecorderConfig::default().queue_plan()
}

fn settings() -> SceneStreamSettings {
    SceneStreamSettings {
        queue_plan: plan(),
        fence_timeout: Duration::from_millis(100),
        rebuild_timeout: Duration::from_millis(300),
        rebuild_poll: Duration::from_millis(5),
    }
}

/// Камера без собственного потребителя очереди: потребителей подключает только управление потоком.
fn camera_without_consumer() -> Arc<CameraSide> {
    let camera = Arc::new(CameraSide::new("2", 1, 0, 60, plan()));
    drop(camera.take_lossless());
    camera
}

/// Движок камеры: перезапуск = новая сессия потока с тем же паспортом и тем решением, что стоит в хабе.
struct RestartingEngine {
    stream: RawFrameStream,
    starts: Mutex<Vec<StreamStart>>,
    requests: AtomicUsize,
}

impl RestartingEngine {
    fn new(stream: RawFrameStream) -> Arc<Self> {
        Arc::new(Self {
            stream,
            starts: Mutex::new(Vec::new()),
            requests: AtomicUsize::new(0),
        })
    }

    fn last_start(&self) -> StreamStart {
        *self
            .starts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last()
            .expect("поток уже перезапускали")
    }
}

impl StreamRestarter for RestartingEngine {
    fn request_restart(&self) -> RestartRequest {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let passport = self.stream.shown_stream_passport().expect("поток идёт");
        let start = self.stream.producer().begin_stream(passport);
        self.starts.lock().unwrap_or_else(PoisonError::into_inner).push(start);
        RestartRequest::Queued
    }
}

/// Движок, который перезапуск принял, но поток не пересобрал (камера отказала: идёт запись).
struct IgnoringEngine;

impl StreamRestarter for IgnoringEngine {
    fn request_restart(&self) -> RestartRequest {
        RestartRequest::Queued
    }
}

struct FullQueueEngine;

impl StreamRestarter for FullQueueEngine {
    fn request_restart(&self) -> RestartRequest {
        RestartRequest::QueueFull
    }
}

struct Rig {
    camera: Arc<CameraSide>,
    secondary: RawFrameStream,
    control: SceneStreamControl,
}

impl Rig {
    fn new() -> Self {
        let camera = camera_without_consumer();
        let secondary = RawFrameStream::new(RawFrameStreamConfig::default());
        let control = SceneStreamControl::new(camera.stream.clone(), secondary.clone(), settings());
        Self {
            camera,
            secondary,
            control,
        }
    }

    fn engine(&self) -> Arc<RestartingEngine> {
        let engine = RestartingEngine::new(self.camera.stream.clone());
        self.control.attach_restarter(engine.clone());
        engine
    }
}

#[test]
fn switching_on_requires_one_restart_and_then_hands_the_recorder_a_ready_stream() {
    let rig = Rig::new();
    let engine = rig.engine();
    assert_eq!(
        rig.control.availability(SceneStream::Main),
        StreamAvailability::CpuReadNotEnabled,
        "поток собран «как сегодня»: сцену снимать нельзя"
    );

    rig.control.set_wanted(RawSceneSwitch::On);
    assert_eq!(rig.control.reconcile(), ReconcileOutcome::RestartRequested);

    let start = engine.last_start();
    assert_eq!(
        start.cpu_read,
        CpuRead::Enabled,
        "новая сессия собрана с чтением процессором"
    );
    assert_eq!(
        start.pool.lossless,
        u32::try_from(plan().queue_depth.get() + plan().held_by_consumer).expect("мало"),
        "пул камеры вырос ровно на очередь рекордера"
    );
    assert_eq!(rig.control.availability(SceneStream::Main), StreamAvailability::Ready);
    assert_eq!(
        rig.control.reconcile(),
        ReconcileOutcome::AlreadyMatches,
        "повторная сверка ничего не перезапускает"
    );
    assert_eq!(engine.requests.load(Ordering::SeqCst), 1);
    assert!(rig.control.take_input(SceneStream::Main).is_ok());
}

#[test]
fn switching_off_returns_the_stream_to_how_it_is_today() {
    let rig = Rig::new();
    let engine = rig.engine();
    rig.control.set_wanted(RawSceneSwitch::On);
    assert_eq!(rig.control.reconcile(), ReconcileOutcome::RestartRequested);
    assert_eq!(rig.control.availability(SceneStream::Main), StreamAvailability::Ready);

    rig.control.set_wanted(RawSceneSwitch::Off);
    assert_eq!(
        rig.control.availability(SceneStream::Main),
        StreamAvailability::CpuReadNotEnabled,
        "потребитель снят сразу, сцену не взять"
    );
    assert!(matches!(
        rig.control.take_input(SceneStream::Main),
        Err(StreamHandoverRefusal::NotReady(StreamAvailability::CpuReadNotEnabled))
    ));
    assert_eq!(rig.control.reconcile(), ReconcileOutcome::RestartRequested);

    let start = engine.last_start();
    assert_eq!(start.cpu_read, CpuRead::Disabled, "без чтения процессором");
    assert_eq!(start.pool.lossless, 0, "пул без очереди рекордера, как до сцен");
    assert_eq!(rig.control.reconcile(), ReconcileOutcome::AlreadyMatches);
}

#[test]
fn an_off_switch_on_a_stream_built_without_cpu_read_costs_nothing() {
    let rig = Rig::new();
    let engine = rig.engine();
    rig.control.set_wanted(RawSceneSwitch::Off);
    assert_eq!(rig.control.reconcile(), ReconcileOutcome::AlreadyMatches);
    assert_eq!(engine.requests.load(Ordering::SeqCst), 0, "ни одного перезапуска");
    assert_eq!(rig.camera.stream.cpu_read_wanted(), raw_frame_stream::CpuReadWanted::No);
}

#[test]
fn a_mismatch_without_an_engine_or_with_a_full_queue_is_reported_and_left_for_the_next_check() {
    let rig = Rig::new();
    rig.control.set_wanted(RawSceneSwitch::On);
    assert_eq!(
        rig.control.reconcile(),
        ReconcileOutcome::RestartNotPossible(RestartRequest::EngineGone),
        "движка камеры нет"
    );
    let full = Rig::new();
    full.control.attach_restarter(Arc::new(FullQueueEngine));
    full.control.set_wanted(RawSceneSwitch::On);
    assert_eq!(
        full.control.reconcile(),
        ReconcileOutcome::RestartNotPossible(RestartRequest::QueueFull)
    );
    assert_eq!(
        full.control.availability(SceneStream::Main),
        StreamAvailability::CpuReadNotEnabled,
        "расхождение осталось: сцену взять нельзя"
    );
}

#[test]
fn ensure_matches_waits_for_the_rebuilt_stream_and_times_out_when_the_camera_refuses() {
    let rig = Rig::new();
    let _engine = rig.engine();
    rig.control.set_wanted(RawSceneSwitch::On);
    assert_eq!(rig.control.ensure_matches(), EnsureOutcome::Rebuilt);
    assert_eq!(rig.control.ensure_matches(), EnsureOutcome::AlreadyMatches);

    let refused = Rig::new();
    refused.control.attach_restarter(Arc::new(IgnoringEngine));
    refused.control.set_wanted(RawSceneSwitch::On);
    assert_eq!(
        refused.control.ensure_matches(),
        EnsureOutcome::TimedOut,
        "поток не вернулся собранным как надо за срок"
    );

    let absent = Rig::new();
    absent.control.set_wanted(RawSceneSwitch::On);
    assert_eq!(
        absent.control.ensure_matches(),
        EnsureOutcome::NotRestarted(RestartRequest::EngineGone)
    );
}

#[test]
fn the_recorder_input_is_one_shot_and_a_fresh_consumer_follows_the_toggle() {
    let rig = Rig::new();
    let _engine = rig.engine();
    rig.control.set_wanted(RawSceneSwitch::On);
    rig.control.reconcile();

    let input = rig.control.take_input(SceneStream::Main).expect("вход потока");
    assert_eq!(input.stream, SceneStream::Main);
    assert!(
        matches!(
            rig.control.take_input(SceneStream::Main),
            Err(StreamHandoverRefusal::NotReady(StreamAvailability::CpuReadNotEnabled))
        ),
        "вход у сцены: второй раз его не отдать"
    );

    // Тумблер дёрнули во время сцены: сцена свой потребитель не теряет и второго не появляется.
    rig.control.set_wanted(RawSceneSwitch::Off);
    rig.control.set_wanted(RawSceneSwitch::On);
    assert!(rig.control.take_input(SceneStream::Main).is_err());

    drop(input);
    rig.control.attach_fresh_consumer(SceneStream::Main);
    assert_eq!(
        rig.control.availability(SceneStream::Main),
        StreamAvailability::Ready,
        "после сцены ждёт свежий потребитель"
    );
    // Лишний вызов не плодит потребителей: вход по-прежнему один.
    rig.control.attach_fresh_consumer(SceneStream::Main);
    assert!(rig.control.take_input(SceneStream::Main).is_ok());
    assert!(rig.control.take_input(SceneStream::Main).is_err());
}

#[test]
fn a_toggle_turned_off_during_a_scene_leaves_no_consumer_behind() {
    let rig = Rig::new();
    let engine = rig.engine();
    rig.control.set_wanted(RawSceneSwitch::On);
    rig.control.reconcile();
    let input = rig.control.take_input(SceneStream::Main).expect("вход потока");

    rig.control.set_wanted(RawSceneSwitch::Off);
    drop(input);
    rig.control.attach_fresh_consumer(SceneStream::Main);

    rig.control.reconcile();
    assert_eq!(engine.last_start().pool.lossless, 0, "очередь не держит буферы камеры");
}

/// Тумблер выключили посреди сцены, и камеру перевернули: новый поток обязан остаться читаемым и с местом под очередь,
/// иначе продолжать сцену было бы не на чем. Желание вступает в силу, когда сцена кончилась.
#[test]
fn a_toggle_turned_off_during_a_scene_does_not_take_the_next_stream_away_from_it() {
    let rig = Rig::new();
    let engine = rig.engine();
    rig.control.set_wanted(RawSceneSwitch::On);
    rig.control.reconcile();
    let input = rig.control.take_input(SceneStream::Main).expect("вход потока");

    rig.control.set_wanted(RawSceneSwitch::Off);
    engine.request_restart(); // переворот посреди сцены: камера начинает новый поток

    let during_scene = engine.last_start();
    assert_eq!(
        during_scene.cpu_read,
        CpuRead::Enabled,
        "сцена ещё идёт: кадры нужны процессору"
    );
    assert!(during_scene.pool.lossless > 0, "и очередь рекордера учтена в пуле");

    drop(input);
    rig.control.attach_fresh_consumer(SceneStream::Main);
    assert_eq!(rig.control.reconcile(), ReconcileOutcome::RestartRequested);
    let after_scene = engine.last_start();
    assert_eq!(
        after_scene.cpu_read,
        CpuRead::Disabled,
        "сцены нет, тумблер выключен: поток «как сегодня»"
    );
    assert_eq!(after_scene.pool.lossless, 0);
}

/// Стоп и сразу переворот: поток начался, когда прежний потребитель уже уничтожен, а свежий ещё не подключён. Такой
/// поток собран без буферов под очередь, и выдать его за готовый нельзя.
#[test]
fn a_stream_started_between_two_consumers_is_not_ready_and_gets_rebuilt() {
    let rig = Rig::new();
    let engine = rig.engine();
    rig.control.set_wanted(RawSceneSwitch::On);
    rig.control.reconcile();
    let input = rig.control.take_input(SceneStream::Main).expect("вход потока");

    drop(input);
    engine.request_restart(); // переворот до того, как служба вернула потоку потребителя
    assert_eq!(engine.last_start().pool.lossless, 0, "очереди в этот миг не было");
    rig.control.attach_fresh_consumer(SceneStream::Main);

    assert_eq!(
        rig.control.availability(SceneStream::Main),
        StreamAvailability::QueueNotInPool
    );
    assert!(matches!(
        rig.control.take_input(SceneStream::Main),
        Err(StreamHandoverRefusal::NotReady(StreamAvailability::QueueNotInPool))
    ));
    assert_eq!(rig.control.reconcile(), ReconcileOutcome::RestartRequested);
    assert_eq!(rig.control.availability(SceneStream::Main), StreamAvailability::Ready);
    assert_eq!(rig.control.reconcile(), ReconcileOutcome::AlreadyMatches);
}

#[test]
fn the_two_sides_are_independent_and_a_missing_stream_is_not_a_failure() {
    let rig = Rig::new();
    let _engine = rig.engine();
    rig.control.set_wanted(RawSceneSwitch::On);
    assert_eq!(
        rig.control.availability(SceneStream::Secondary),
        StreamAvailability::NoStream,
        "вторичного потока нет"
    );
    assert_eq!(
        rig.secondary.cpu_read_wanted(),
        raw_frame_stream::CpuReadWanted::Yes,
        "но желание поставлено: когда вторая камера включится, она сразу собрана верно"
    );
    assert!(rig.control.frame_budget(SceneStream::Secondary).is_none());
    assert!(rig.control.next_frame_sequence(SceneStream::Secondary).is_none());
    assert_eq!(
        rig.control.reconcile(),
        ReconcileOutcome::RestartRequested,
        "основной поток собран иначе"
    );
}

#[test]
fn frame_budget_and_sequence_come_from_the_running_stream() {
    let rig = Rig::new();
    let budget = rig.control.frame_budget(SceneStream::Main).expect("поток идёт");
    assert_eq!(budget.frames_per_second, 60);
    assert!(
        budget.bytes_per_frame >= 80 * 48,
        "запись кадра не меньше самого буфера (RAW10 64×48, шаг 80), получили {}",
        budget.bytes_per_frame
    );

    let before = rig.control.next_frame_sequence(SceneStream::Main).expect("поток идёт");
    rig.camera.offer_settled(3);
    let after = rig.control.next_frame_sequence(SceneStream::Main).expect("поток идёт");
    assert_eq!(after.0, before.0 + 3, "номер — настоящий счётчик хаба, а не оценка");

    rig.camera.end_stream();
    assert!(rig.control.next_frame_sequence(SceneStream::Main).is_none());
    assert_eq!(
        rig.control.availability(SceneStream::Main),
        StreamAvailability::NoStream
    );
}

// ---- Сборка платформы -----------------------------------------------------------------------------------------

mod assembly {
    use std::num::NonZeroU32;

    use super::*;
    use camera_contract::raw_metadata::CameraDescriptionSource;
    use common::{CoolPhone, FakeDescriptions, TestDir};
    use fasticamera::scene_platform::{
        ConfigTextSource, ScenePlatformParts, SharedGyroSource, assemble_wiring, create_stream_control,
    };
    use fasticamera::scene_recording::RawSceneSection;
    use raw_series::scene::ConfigPart;
    use shell_contract::motion::{GyroRequest, MotionSource, SensorRate};
    use shell_contract::raw_sensor::fake::FakeSceneSensorSource;

    fn streams() -> (RawFrameStream, RawFrameStream) {
        (
            RawFrameStream::new(RawFrameStreamConfig::default()),
            RawFrameStream::new(RawFrameStreamConfig::default()),
        )
    }

    /// Источник движения без датчиков: до них эти тесты не доходят.
    struct NoMotion;

    impl MotionSource for NoMotion {
        fn start_gyro(
            &self,
            _request: GyroRequest,
        ) -> Result<shell_contract::motion::GyroSubscription, shell_contract::motion::SensorSourceError> {
            Err(shell_contract::motion::SensorSourceError::SensorAbsent { sensor: "gyroscope" })
        }

        fn start_orientation(
            &self,
        ) -> Result<shell_contract::motion::OrientationSubscription, shell_contract::motion::SensorSourceError>
        {
            Err(shell_contract::motion::SensorSourceError::SensorAbsent { sensor: "orientation" })
        }

        fn start_gravity(
            &self,
        ) -> Result<shell_contract::gravity::GravitySubscription, shell_contract::motion::SensorSourceError> {
            Err(shell_contract::motion::SensorSourceError::SensorAbsent { sensor: "gravity" })
        }
    }

    fn parts(config_sources: Vec<ConfigTextSource>) -> ScenePlatformParts {
        let shared_gyro = Arc::new(SharedGyroSource::new(Arc::new(NoMotion)));
        ScenePlatformParts {
            motion: shared_gyro.clone(),
            scene_gyro: shared_gyro,
            gyro_request: GyroRequest {
                rate: SensorRate::new(NonZeroU32::new(400).expect("400")),
                retained: Duration::from_secs(5),
            },
            platform_sensors: Arc::new(FakeSceneSensorSource::new(Vec::new())),
            audio_capture: None,
            thermal: Arc::new(CoolPhone),
            camera_descriptions: Arc::new(FakeDescriptions::default()) as Arc<dyn CameraDescriptionSource>,
            full_result_copy: Arc::new(camera_android::FullResultCopySwitch::new()),
            config_sources,
            time: SystemTimeSource::shared(),
            denoise_memory: Arc::new(
                fasticamera::scene_platform::PresetBankDenoiseMemory::from_bank(
                    &denoise_model::DenoisePresetBank::default(),
                )
                .expect("память шумодава считается"),
            ),
        }
    }

    #[test]
    fn without_a_scenes_directory_nothing_is_created_and_the_streams_stay_as_they_are_today() {
        let (main, secondary) = streams();
        let section = RawSceneSection::default();
        assert!(section.directory.is_none());

        let control = create_stream_control(&section, main.clone(), secondary.clone(), RawSceneSwitch::On);

        assert!(control.is_none(), "службы сцены нет");
        assert_eq!(
            main.cpu_read_wanted(),
            raw_frame_stream::CpuReadWanted::No,
            "нулевая цена: флага нет"
        );
        assert_eq!(secondary.cpu_read_wanted(), raw_frame_stream::CpuReadWanted::No);
    }

    #[test]
    fn with_a_directory_the_initial_toggle_reaches_both_streams_before_the_camera_starts() {
        let root = TestDir::new("assembly-wanted");
        let section = RawSceneSection {
            directory: Some(root.path().join("raw-scenes")),
            ..RawSceneSection::default()
        };
        let (main, secondary) = streams();

        let control = create_stream_control(&section, main.clone(), secondary.clone(), RawSceneSwitch::On)
            .expect("каталог задан");

        assert_eq!(main.cpu_read_wanted(), raw_frame_stream::CpuReadWanted::Yes);
        assert_eq!(secondary.cpu_read_wanted(), raw_frame_stream::CpuReadWanted::Yes);
        // Потоков ещё нет (камера не стартовала), но уже готов потребитель очереди: пул первого потока учтёт рекордер.
        assert_eq!(control.availability(SceneStream::Main), StreamAvailability::NoStream);

        let off =
            create_stream_control(&section, streams().0, streams().1, RawSceneSwitch::Off).expect("каталог задан");
        assert_eq!(off.availability(SceneStream::Main), StreamAvailability::NoStream);
    }

    #[test]
    fn the_assembled_ports_work_for_real_free_space_clock_config_and_the_restart_wiring() {
        let root = TestDir::new("assembly-ports");
        let directory = root.path().join("raw-scenes");
        std::fs::create_dir_all(&directory).expect("каталог сцен");
        let section = RawSceneSection {
            directory: Some(directory.clone()),
            ..RawSceneSection::default()
        };
        let (main, secondary) = streams();
        let control = create_stream_control(&section, main, secondary, RawSceneSwitch::Off).expect("каталог задан");

        let wiring = assemble_wiring(
            &section,
            &control,
            parts(vec![ConfigTextSource::Text {
                part: ConfigPart::LaunchConfig,
                json_text: r#"{"raw_scene":{}}"#.to_owned(),
            }]),
        )
        .expect("служба собрана");

        let free = wiring
            .platform
            .recorder_ports
            .free_space
            .free_bytes(&directory)
            .expect("место");
        assert!(free > 0, "настоящий statvfs");
        assert!(
            wiring
                .platform
                .recorder_ports
                .time
                .boottime()
                .expect("часы читаются")
                .as_nanos()
                > 0,
            "настоящие часы"
        );
        let snapshots = wiring.platform.config.snapshots();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].json_text, r#"{"raw_scene":{}}"#);
        assert!(wiring.stream_port.is_some(), "взвод видео получит порт потоков");
        assert_eq!(wiring.config.directory.as_deref(), Some(directory.as_path()));
        // Сенсорам сцены, которых нет, служба отказывает именем гироскопа, а не паникой.
        assert!(
            wiring
                .platform
                .sensors
                .open_feeds()
                .err()
                .is_some_and(|refusal| refusal.message.contains("гироскоп"))
        );
    }
}
