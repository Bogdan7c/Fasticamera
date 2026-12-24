//! Запись настоящим кодером в СОБРАННОМ приложении: камера (подставная) → рендер на RADV → готовые кадры → `ffmpeg`
//! → муксер приложения → файл. Взвод, старт, пауза, продолжение, фото во время записи и остановку делает само
//! приложение сценарием `video-record-pause-still`; тест сверяет принятое службой записи с тем, что рендер отдал
//! кодеру по журналу «чёрный ящик», и проверяет опубликованный файл.
//!
//! Части платформы, кроме записи, — те же, что у `fasticamera-app/tests/assembled_app`. Нужны `ffmpeg` и VAAPI.
//! Нет GPU — `FASTICAMERA_SKIP_GPU_TESTS=1` пропускает тест строкой `SKIP`.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "в тестах падение и есть сигнал о провале"
)]

#[path = "../../fasticamera-app/tests/video_recording_end_to_end/audio_fakes.rs"]
#[allow(dead_code, reason = "общие подделки звука: тесту нужна часть")]
mod audio_fakes;
#[path = "../../fasticamera-app/tests/assembled_app/calls.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod calls;
#[path = "../../fasticamera-app/tests/assembled_app/camera.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod camera;
#[path = "../../fasticamera-app/tests/assembled_app/config.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod config;
#[path = "../../fasticamera-app/tests/assembled_app/display.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod display;
#[path = "../../fasticamera-app/tests/assembled_app/gpu_lock.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod gpu_lock;
#[path = "../../fasticamera-app/tests/assembled_app/headless_surface.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod headless_surface;
#[path = "../../fasticamera-app/tests/assembled_app/journal.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod journal;
#[path = "../../fasticamera-app/tests/assembled_app/output.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod output;
#[path = "../../fasticamera-app/tests/assembled_app/scene.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod scene;
#[path = "../../fasticamera-app/tests/assembled_app/scratch.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod scratch;
#[path = "../../fasticamera-app/tests/assembled_app/shell.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod shell;
#[path = "../../fasticamera-app/tests/assembled_app/still_ports.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod still_ports;
#[path = "../../fasticamera-app/tests/assembled_app/vsync.rs"]
#[allow(dead_code, reason = "общие части ПК-платформы: тесту нужна часть")]
mod vsync;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use app_config::{LegacyWhiteSource, SettingsStore};
use camera_core::fake::FakeBackendControl;
use camera_source::NoticeBoard;
use desktop_platform::event_link::EventLink;
use desktop_platform::recorder::{
    DesktopRecorderConfig, DesktopVideoRecorder, MUXER_NOTICE_KEY, RecorderDirectories, RecordingLog, RecordingReport,
    RecordingState,
};
use desktop_platform::run_journal::RunJournal;
use desktop_platform::stubs::refusal::{CommandRefusals, PlatformFailureCounter};
use fasticamera::app_assembly::{AppLaunch, LaunchLook, PerformanceHintSupport, PlatformParts, assemble_app};
use fasticamera::app_directory::AppDirectory;
use fasticamera::flight_recorder::{FlightRecorder, RecorderIdentity};
use fasticamera::runtime_config::RuntimeConfig;
use fasticamera::scenario::Scenario;
use settings_contract::{DebugLayer, LayerSwitch, SettingChange};
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::{ShellQueueConfig, shell_event_channel};
use shell_contract::surface::{SurfaceGeneration, SurfaceSize};
use shell_contract::time_source::SystemTimeSource;

use audio_fakes::FakeAudioCaptureService;
use calls::CallLog;
use camera::{CameraOperator, PcCameraPlatform};
use config::ConfigSpec;
use display::{DisplayProbe, PcDisplayPlatform};
use gpu_lock::{lock_gpu, skip_if_gpu_missing};
use headless_surface::headless_surface;
use journal::{JournalFile, read_journals_when_complete};
use output::collecting_output;
use scratch::Scratch;
use shell::PcShellPlatform;
use still_ports::PcStillPorts;

/// Подготовка экрана, два отрезка записи по 2,5 с, пауза 2 с, остановка, фото.
const SCENARIO_TIMEOUT: Duration = Duration::from_secs(120);
const ROUTER_EXIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Размер экрана OnePlus 11 (портрет): экран камеры рассчитан на такой.
const PHONE_SURFACE: SurfaceSize = SurfaceSize {
    width_px: 1080,
    height_px: 2412,
};
const SCREEN_SURFACE_GENERATION: u64 = 1;
/// Пауза сценария (`PAUSE_HOLD_MS`), нс: без вычитания паузы шкала файла имела бы такую дыру.
const SCENARIO_PAUSE_NS: i64 = 2_000_000_000;
/// За два отрезка по 2,5 с при 30 к/с подставной камеры меньше означало бы потерю большей части потока.
const MIN_RECORDED_FRAMES: usize = 60;
/// Гонка самого сценария, не записи: фото HEIF он просит на первом же такте записи, и на медленном ПК метаданные
/// первого живого кадра ещё могут не дойти.
const SCENARIO_RACE_VIOLATION: &str = "HEIF видеофото: метаданные живого кадра";

/// Что осталось после прогона приложения.
struct RunOutcome {
    report: serde_json::Value,
    log: RecordingLog,
    notices: NoticeBoard,
    journals: Vec<JournalFile>,
    /// Всё, что лежит в папках приложения и записи после остановки.
    files: Vec<PathBuf>,
    /// Папки прогона: удаляются вместе с итогом, поэтому ролик ещё можно прочитать.
    _workspace: Scratch,
}

fn files_under(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("папка читается") {
        let path = entry.expect("запись папки").path();
        if path.is_dir() {
            files_under(&path, found);
        } else {
            found.push(path);
        }
    }
}

fn enable_encoder_journal_layer(app_path: &Path, config: &RuntimeConfig) {
    let opened = SettingsStore::open(app_path, config.app_config(), LegacyWhiteSource::UnavailableThisRun)
        .expect("хранилище настроек открывается");
    let outcome = opened.store.apply(SettingChange::DebugLayer {
        layer: DebugLayer::SpeedEncoder,
        switch: LayerSwitch::On,
    });
    assert!(
        !matches!(outcome, app_config::ChangeOutcome::Rejected(_)),
        "{outcome:?}"
    );
    assert_eq!(opened.store.flush(), app_config::FlushOutcome::Completed);
}

/// Собирает приложение из ПК-платформы с приёмником записи и прогоняет сценарий. `None` — GPU нет (`SKIP`).
fn run_scenario(scenario: &str) -> Option<RunOutcome> {
    let workspace = Scratch::new("recorder-app");
    let app_path = workspace.subdirectory("app");
    let video_path = workspace.subdirectory("video");
    let journal_path = workspace.subdirectory("journal");
    let run_path = workspace.subdirectory("run");

    let config_spec = ConfigSpec::new("pc-recorder").with_journal_directory(&journal_path);
    let config_text = config_spec.json_text();
    let config = config_spec.parse();
    // Слой журнала «скорость и кодер» (записи `encoder_present`) включается настройкой, как делает человек.
    enable_encoder_journal_layer(&app_path, &config);
    let app_directory = AppDirectory::new(app_path.to_string_lossy().into_owned()).expect("папка приложения");
    let flight_recorder = FlightRecorder::start(config.flight_recorder(), RecorderIdentity::from_config(&config));

    let calls = CallLog::default();
    let (sender, receiver) = shell_event_channel(ShellQueueConfig::default()).expect("очередь");
    let run_journal = RunJournal::open(&run_path, SystemTimeSource::shared()).expect("журнал прогона");
    let link = EventLink::new(sender.clone());
    let refusals = CommandRefusals::new(run_journal, link.clone(), PlatformFailureCounter::new());
    let notices = NoticeBoard::default();
    let encoder_config = DesktopRecorderConfig::from_json(include_str!("../config/recorder.json"))
        .expect("настройки кодера из репозитория");
    let recorder = DesktopVideoRecorder::new(
        refusals,
        encoder_config,
        RecorderDirectories {
            media: video_path.clone(),
            private: video_path.clone(),
        },
    )
    .with_notices(notices.clone())
    .with_microphone();
    let log = recorder.recording_log();

    let (scenario_output, output) = collecting_output();
    let operator = CameraOperator::new(FakeBackendControl::new());
    let display = DisplayProbe::default();
    let parts = PlatformParts {
        shell: Box::new(PcShellPlatform {
            events: receiver,
            video_recorder: Arc::new(recorder),
            microphone: Arc::new(FakeAudioCaptureService::live()),
            time: SystemTimeSource::shared(),
            still: PcStillPorts::default(),
            refusal: None,
            calls: calls.clone(),
        }),
        display: Box::new(PcDisplayPlatform {
            probe: display.clone(),
            calls: calls.clone(),
        }),
        camera: Box::new(PcCameraPlatform {
            operator: operator.clone(),
            calls: calls.clone(),
        }),
        performance_hints: PerformanceHintSupport::Absent,
        scenario_output: Box::new(scenario_output),
        time: SystemTimeSource::shared(),
    };
    let app = assemble_app(
        AppLaunch {
            config: &config,
            launch_config_text: Some(&config_text),
            app_directory: &app_directory,
            flight_recorder: flight_recorder.link().clone(),
            look: LaunchLook::FromLibrary,
        },
        parts,
    )
    .unwrap_or_else(|error| panic!("приложение собралось: {error}"));
    if skip_if_gpu_missing(display.gpu_failure()) {
        operator.stop_and_join();
        return None;
    }

    for event in [
        ShellEvent::SurfaceCreated(headless_surface(SCREEN_SURFACE_GENERATION)),
        ShellEvent::SurfaceChanged {
            generation: SurfaceGeneration::new(SCREEN_SURFACE_GENERATION),
            size: PHONE_SURFACE,
        },
        ShellEvent::Resumed,
    ] {
        sender.send(event);
    }
    let parsed = Scenario::parse(scenario)
        .expect("сценарий известен")
        .observing()
        .expect("сценарий наблюдающий");
    app.start_observing(parsed).expect("маршрутизатор принял сценарий");
    let report = output
        .wait_result(SCENARIO_TIMEOUT)
        .unwrap_or_else(|reason| panic!("{reason}"));

    // Остановка как при закрытии приложения: камера молчит, отправители очереди отпущены.
    operator.stop_and_join();
    link.revoke();
    drop(sender);
    let (done_sender, done) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _receiver_gone = done_sender.send(app.wait_for_router_exit().map_err(|lost| lost.to_string()));
    });
    done.recv_timeout(ROUTER_EXIT_TIMEOUT)
        .expect("маршрутизатор кончился")
        .expect("маршрутизатор вернулся штатно");
    waiter.join().expect("поток ожидания");

    let journals = read_journals_when_complete(&journal_path);
    drop(flight_recorder);
    let mut files = Vec::new();
    files_under(&app_path, &mut files);
    files_under(&video_path, &mut files);
    Some(RunOutcome {
        report,
        log,
        notices,
        journals,
        files,
        _workspace: workspace,
    })
}

/// Кадры, которые рендер поставил кодеру по журналу: номер показа → метка.
fn journaled_frames(journals: &[JournalFile], kind: &str, id_field: &str, outcome: &str) -> BTreeMap<u64, i64> {
    let mut frames = BTreeMap::new();
    for line in journals.iter().flat_map(|file| file.of_kind(kind)) {
        if line["outcome"] != outcome {
            continue;
        }
        let present_id = line[id_field].as_u64().expect("номер показа в записи");
        let pts_ns = line["pts_ns"].as_i64().expect("метка в записи");
        assert!(
            frames.insert(present_id, pts_ns).is_none(),
            "журнал называет показ {present_id} дважды"
        );
    }
    frames
}

fn assert_frames_and_timeline(report: &RecordingReport) {
    assert_eq!(report.state, RecordingState::Finished);
    assert!(
        report.frames.len() >= MIN_RECORDED_FRAMES,
        "принято кадров: {}",
        report.frames.len()
    );
    let ids: Vec<u32> = report.frames.iter().map(|frame| frame.present_id).collect();
    let expected: Vec<u32> = (1..).take(ids.len()).collect();
    assert_eq!(ids, expected, "каждый показ принят ровно один раз, без дыр");
    assert_eq!(
        (report.repeated_frames, report.missing_frames, report.frames_after_close),
        (0, 0, 0)
    );
    assert_eq!(report.forced_pts_steps, 0, "метки кодера растут сами");
    for pair in report.frames.windows(2) {
        let step_ns = pair[1].pts_ns - pair[0].pts_ns;
        assert!(step_ns > 0, "метки строго растут: {pair:?}");
        // Пауза вычтена: на шкале файла нет дыры размером с паузу.
        assert!(step_ns < SCENARIO_PAUSE_NS / 2, "дыра на шкале файла: {pair:?}");
        assert!(pair[1].file_pts_us > pair[0].file_pts_us);
    }
    assert_eq!(report.frames[0].file_pts_us, 0);
}

#[test]
fn application_records_with_pause_and_every_encoder_frame_reaches_the_receiver_once() {
    let _gpu = lock_gpu();
    let Some(run) = run_scenario("video-record-pause-still") else {
        return;
    };

    let unexpected: Vec<&str> = run.report["report"]["violations"]
        .as_array()
        .expect("нарушения сценария")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .filter(|violation| !violation.starts_with(SCENARIO_RACE_VIOLATION))
        .collect();
    assert!(unexpected.is_empty(), "{}", run.report);

    let reports = run.log.reports();
    assert_eq!(reports.len(), 1, "сценарий записывает один ролик");
    assert_frames_and_timeline(&reports[0]);

    let received: BTreeMap<u64, i64> = reports[0]
        .frames
        .iter()
        .map(|frame| (u64::from(frame.present_id), frame.pts_ns))
        .collect();
    let submitted = journaled_frames(&run.journals, "encoder_submit", "encoder_present_id", "queued");
    assert_eq!(received, submitted, "принято ровно то, что рендер поставил кодеру");
    let presented = journaled_frames(&run.journals, "encoder_present", "present_id", "presented");
    assert_eq!(received, presented, "каждый удачный показ кодеру дошёл до приёмника");

    assert!(
        run.notices
            .snapshot()
            .iter()
            .any(|notice| notice.key.as_str() == MUXER_NOTICE_KEY),
        "пометка «файл собран своим муксером» на доске"
    );
    let videos: Vec<&PathBuf> = run
        .files
        .iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| ["mp4", "mov", "draft"].iter().any(|video| extension == *video))
        })
        .collect();
    let published = reports[0].published_file.clone().expect("файл опубликован");
    assert_eq!(videos, [&published], "ровно один ролик и никаких черновиков");
    assert_eq!(
        decoded_video_frames(&published),
        reports[0].frames.len(),
        "в файле ровно принятые кадры, и он декодируется без ошибок"
    );
}

/// Декодирует ролик целиком чужой реализацией и возвращает число кадров; любая ошибка декодера роняет тест.
fn decoded_video_frames(file: &Path) -> usize {
    let output = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-count_frames"])
        .args(["-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
        .arg(file)
        .output()
        .expect("ffprobe запускается");
    let complaints = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && complaints.trim().is_empty(), "{complaints}");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .expect("число кадров")
}
