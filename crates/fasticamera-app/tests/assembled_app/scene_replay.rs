//! Порты прогона сцены (`sim-10`) на собранном приложении: действие, поданное портом, доходит до владельца (его
//! запись появляется в журнале прогона с тем, что владелец принял, и с происхождением), запись видео пишет свой
//! журнал по названному пути.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fasticamera::scene_replay::{
    ActionOutcome, HumanAction, HumanActionPort, LayerSet, Readiness, RecordOrigin, RunCloseOutcome, RunDirector,
    RunMode, RunOpenOutcome,
};
use serde_json::{Value, json};
use video_contract::PcmBitDepth;

use super::app::{AppSpec, LaunchedApp, launch_pc_app};
use super::config::ConfigSpec;
use super::gpu_lock::{lock_gpu, skip_if_gpu_missing};
use super::hevc::{ClipSize, generate_clip_sized};
use super::scratch::Scratch;
use super::video_file::external_tools_missing;

/// Предел ожидания одного шага приложения на настоящих часах.
const STEP_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(20);
/// Размер клипа «кодера»: тесту важны записи журнала, а не картинка.
const CLIP: ClipSize = ClipSize {
    width: 1280,
    height: 720,
};

fn until<Value>(what: &str, mut attempt: impl FnMut() -> Result<Value, String>) -> Value {
    let deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        match attempt() {
            Ok(value) => return value,
            Err(last) => assert!(Instant::now() < deadline, "{what} не наступило: {last}"),
        }
        std::thread::sleep(POLL);
    }
}

fn enter_and_wait(director: &RunDirector, mode: RunMode) {
    until("выбор режима принят", || {
        match director.enter_mode(mode) {
            ActionOutcome::Applied => Ok(()),
            other => Err(format!("{other:?}")),
        }
    });
    until("готовность режима", || match director.is_ready() {
        Readiness::Ready => Ok(()),
        Readiness::Waiting { what } => Err(what.to_owned()),
    });
}

fn applied(port: &HumanActionPort, origin: RecordOrigin, action: HumanAction) {
    assert_eq!(port.apply(origin, &action), ActionOutcome::Applied, "{action:?}");
}

/// Ждёт строку журнала с данным признаком: владелец пишет её на своём ходу, а не в момент подачи.
fn line_appears(path: &Path, what: &str, matches: impl Fn(&Value) -> bool) -> Value {
    until(what, || {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|line| matches(line))
            .ok_or_else(|| format!("строк {}", text.lines().count()))
    })
}

fn action_line(path: &Path, action: &str) -> Value {
    line_appears(path, action, |line| {
        line["action"] == action && line["cause"] != "journal_file_start"
    })
}

fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("журнал прогона лежит по названному пути")
        .lines()
        .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
        .collect()
}

fn launch(label: &str, clip_directory: &Scratch) -> Option<LaunchedApp> {
    let clip = Arc::new(generate_clip_sized(clip_directory.path(), CLIP).expect("клип HEVC собран ffmpeg"));
    let app = launch_pc_app(
        label,
        AppSpec {
            config: ConfigSpec::new("pc-scene-replay"),
            shell_refusal: None,
            clip,
            wav_bit_depth: PcmBitDepth::Bits24,
        },
    )
    .unwrap_or_else(|failed| panic!("общая сборка: {}", failed.error));
    if skip_if_gpu_missing(app.gpu_failure()) {
        return None;
    }
    Some(app)
}

#[test]
fn replayed_and_agent_actions_reach_their_owners_and_land_in_the_video_run_journal() {
    if let Some(reason) = external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _gpu = lock_gpu();
    let clip_directory = Scratch::new("replay-clip");
    let Some(mut app) = launch("scene-replay", &clip_directory) else {
        return;
    };
    let assembled = app.app.as_ref().expect("приложение собрано");
    let (port, director) = (assembled.human_actions(), assembled.run_director());

    // Экрана ещё нет: действие экрана отклоняется с причиной, а не теряется.
    assert!(
        matches!(
            port.apply(RecordOrigin::Recorded, &HumanAction::RecordStart),
            ActionOutcome::Refused { .. }
        ),
        "без экрана запись не начать"
    );
    app.show_screen();
    enter_and_wait(&director, RunMode::Video);
    assert!(
        matches!(
            port.apply(RecordOrigin::Recorded, &HumanAction::RecordStop),
            ActionOutcome::Refused { .. }
        ),
        "стоп без записи не должен нажать затвор"
    );

    // Правка агента подана ДО начала журнала.
    assert_eq!(
        director.override_setting("advanced.metering_period", json!(9)),
        ActionOutcome::Applied
    );
    assert!(
        matches!(
            director.override_setting("advanced.no_such_setting", json!(1)),
            ActionOutcome::Refused { .. }
        ),
        "неизвестный путь — отказ"
    );
    let run_directory = Scratch::new("replay-run");
    let path = run_directory.path().join("run.journal.jsonl");
    let opened = director
        .begin_run_journal(&path, LayerSet::empty())
        .expect("журнал доступен");
    assert!(matches!(opened, RunOpenOutcome::Reserved { .. }), "{opened:?}");

    assert_eq!(
        director.start_video_record(RecordOrigin::Recorded),
        ActionOutcome::Applied
    );
    action_line(&path, "record_start");

    applied(
        &port,
        RecordOrigin::Recorded,
        HumanAction::ExposureBias {
            bias: camera_contract::control::ExposureBias::from_ev(1.0).expect("число"),
        },
    );
    action_line(&path, "exposure_bias");
    applied(
        &port,
        RecordOrigin::Recorded,
        HumanAction::MeteringPoint {
            rect: [0.2, 0.3, 0.1, 0.1 * 4.0 / 3.0],
            lock: frame_journal::record::LockState::Unlocked,
        },
    );
    let tap = action_line(&path, "metering_point");
    applied(
        &port,
        RecordOrigin::Agent,
        HumanAction::Torch {
            mode: camera_contract::flash::VideoTorchMode::On,
        },
    );
    action_line(&path, "torch");
    applied(&port, RecordOrigin::Recorded, HumanAction::RecordPause);
    action_line(&path, "record_pause");
    applied(&port, RecordOrigin::Recorded, HumanAction::RecordResume);
    action_line(&path, "record_resume");
    applied(&port, RecordOrigin::Recorded, HumanAction::PhotoInRecording);
    action_line(&path, "photo_in_recording");
    // Записанная правка той же настройки не перебивает агента, другой — применяется.
    assert!(matches!(
        port.apply(
            RecordOrigin::Recorded,
            &HumanAction::SettingsChange {
                changes: vec![app_config::SettingsLeafChange {
                    path: "advanced.metering_period".to_owned(),
                    value: json!(2),
                }],
            },
        ),
        ActionOutcome::Refused { .. }
    ));

    assert_eq!(
        director.stop_video_record(RecordOrigin::Recorded),
        ActionOutcome::Applied
    );
    let closed = director.end_run_journal();
    assert!(matches!(closed, RunCloseOutcome::Closed(_)), "{closed:?}");
    app.shut_down().expect("приложение остановилось штатно");

    let lines = read_lines(&path);
    assert_eq!(
        lines[0]["mode"], "video",
        "журнал записи лёг по пути прогона: {}",
        lines[0]
    );
    assert_eq!(lines.last().expect("строки")["k"], "footer");
    assert_eq!(
        std::fs::read_dir(&app.journal_directory).expect("каталог").count(),
        0,
        "второго журнала (по дате) нет"
    );
    let origin_of = |action: &str| -> Vec<&str> {
        lines
            .iter()
            .filter(|line| line["action"] == action && line["cause"] != "journal_file_start")
            .map(|line| line["origin"].as_str().unwrap_or("нет"))
            .collect()
    };
    for action in [
        "record_start",
        "exposure_bias",
        "metering_point",
        "record_pause",
        "record_resume",
    ] {
        assert_eq!(origin_of(action), ["recorded"], "{action}");
    }
    assert_eq!(origin_of("photo_in_recording"), ["recorded"]);
    assert_eq!(origin_of("record_stop"), ["recorded"]);
    assert_eq!(origin_of("torch"), ["agent"]);
    // Прямоугольник тапа тот же, что подан: разворота искажения второй раз нет и точка восстановлена.
    let rect: Vec<f64> = tap["rect"]
        .as_array()
        .expect("прямоугольник")
        .iter()
        .map(|value| value.as_f64().expect("число"))
        .collect();
    assert!((rect[0] + rect[2] / 2.0 - 0.25).abs() < 0.002, "{rect:?}");
    assert!(
        (rect[1] + rect[3] / 2.0 - (0.3 + 0.1 * 2.0 / 3.0)).abs() < 0.002,
        "{rect:?}"
    );
    // Правка агента, поданная до начала журнала, названа в нём.
    assert!(
        lines.iter().any(|line| line["k"] == "settings_change"
            && line["origin"] == "agent"
            && line["changes"] == json!([{"path": "advanced.metering_period", "value": 9}])),
        "правка агента в журнале"
    );
}

#[test]
fn photo_mode_run_journal_is_written_without_video_and_refuses_record_buttons() {
    if let Some(reason) = external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _gpu = lock_gpu();
    let clip_directory = Scratch::new("replay-photo-clip");
    let Some(mut app) = launch("scene-replay-photo", &clip_directory) else {
        return;
    };
    let assembled = app.app.as_ref().expect("приложение собрано");
    let (port, director) = (assembled.human_actions(), assembled.run_director());
    app.show_screen();
    enter_and_wait(&director, RunMode::Photo);

    let run_directory = Scratch::new("replay-photo-run");
    let path = run_directory.path().join("run.journal.jsonl");
    let opened = director
        .begin_run_journal(&path, LayerSet::empty())
        .expect("журнал доступен");
    assert!(matches!(opened, RunOpenOutcome::Opened { .. }), "{opened:?}");
    assert!(matches!(
        port.apply(RecordOrigin::Recorded, &HumanAction::RecordStart),
        ActionOutcome::Refused { .. }
    ));
    applied(
        &port,
        RecordOrigin::Recorded,
        HumanAction::ExposureBias {
            bias: camera_contract::control::ExposureBias::from_ev(-1.0).expect("число"),
        },
    );
    let bias = action_line(&path, "exposure_bias");
    assert_eq!(
        (bias["origin"].as_str(), bias["ev"].as_f64()),
        (Some("recorded"), Some(-1.0))
    );
    applied(
        &port,
        RecordOrigin::Agent,
        HumanAction::LensIntent {
            intent: camera_contract::zoom::LensIntent::without_standby(
                camera_contract::ids::LensFacing::Back,
                camera_contract::zoom::ZoomRatio::new(2.0).expect("зум"),
                camera_contract::zoom::ZoomGesture::Discrete,
            ),
        },
    );
    let lens = action_line(&path, "lens_intent");
    assert_eq!(
        (lens["origin"].as_str(), lens["ratio"].as_f64()),
        (Some("agent"), Some(2.0))
    );
    let mut recipe = look_contract::LookRecipe {
        base: look_contract::ToneBaseModel::Aces,
        settings: look_contract::LookSettings::NEUTRAL,
    };
    recipe.settings.contrast = look_contract::LookKnob::new(0.5).expect("ручка");
    applied(
        &port,
        RecordOrigin::Agent,
        HumanAction::LookRecipe {
            recipe: Box::new(recipe.clone()),
        },
    );
    let look = line_appears(&path, "look_recipe агента", |line| {
        line["k"] == "look_recipe" && line["origin"] == "agent"
    });
    assert_eq!(look["recipe"], serde_json::to_value(&recipe).expect("рецепт"), "{look}");

    let closed = director.end_run_journal();
    assert!(matches!(closed, RunCloseOutcome::Closed(_)), "{closed:?}");
    app.shut_down().expect("приложение остановилось штатно");
    let lines = read_lines(&path);
    assert_eq!(lines[0]["mode"], "run", "{}", lines[0]);
    assert!(
        lines.iter().any(|line| line["k"] == "camera_frame"),
        "кадры камеры дошли до журнала"
    );
}
