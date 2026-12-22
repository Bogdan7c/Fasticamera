//! Пошаговые прогоны сцены целиком, отдельными процессами, как их запускает агент: повторяются побитово, от темпа и
//! помех не зависят, действия человека и правки агента стоят на своих местах, дыра сцены остаётся дырой.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::io::{BufRead, BufReader, Write};
use std::num::NonZeroU32;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use fasticamera_desktop::test_dirs::ScratchDir;
use raw_series::InterruptionCause;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticTruth};
use serde_json::{Value, json};
use support::scene_app::json_lines;
use support::scenes::{SceneSpec, write_scene_from};
use support::{gpu_skip_allowed, gpu_turn, poll_until};

const TOOL: &str = env!("CARGO_BIN_EXE_fasticamera-desktop");
const JOURNAL: &str = "run.journal.jsonl";
/// Снимок первого кадра синтетической сцены и её период: действия ссылаются на метки кадров.
const FIRST_FRAME_NS: i64 = 5_000_000_000;
const FRAME_PERIOD_NS: i64 = 16_666_667;

/// Метка сенсора кадра сцены с этим номером.
fn stamp(frame: i64) -> i64 {
    FIRST_FRAME_NS + frame * FRAME_PERIOD_NS
}

/// Действие человека для журнала сцены: после какого кадра и поля записи.
struct Act(i64, Value);

/// Журнал сцены с действиями в данном порядке.
fn journal(acts: &[Act]) -> String {
    let mut lines = vec![json!({"k": "header", "schema": 3})];
    for (n, Act(after_frame, fields)) in acts.iter().enumerate() {
        let sensor_ns = stamp(*after_frame);
        let mut line = json!({"t": sensor_ns, "n": n + 1, "k": "action", "after": {"sensor_ns": sensor_ns}});
        line.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        lines.push(line);
    }
    lines.iter().map(|line| format!("{line}\n")).collect()
}

fn bias(ev: f64) -> Value {
    json!({"action": "exposure_bias", "ev": ev})
}

fn ultra_wide() -> Value {
    json!({"action": "lens_intent", "facing": "back", "ratio": 0.5, "gesture": "discrete", "standby": "not_needed"})
}

fn point() -> Value {
    json!({"action": "metering_point", "request": 1, "rect": [0.2, 0.3, 0.1, 0.13], "lock": "unlocked"})
}

struct Scene {
    scratch: ScratchDir,
    path: PathBuf,
    truth: SyntheticTruth,
}

fn scene(label: &str, acts: Vec<SyntheticAct>, human: &[Act]) -> Scene {
    let scratch = ScratchDir::new(label).expect("папка");
    let path = scratch.path().join("scene");
    let spec = SceneSpec {
        journal: Some(journal(human)),
        ..SceneSpec::acts(acts)
    };
    let truth = write_scene_from(&path, label, spec);
    Scene { scratch, path, truth }
}

impl Scene {
    fn tool(&self, command: &str, extra: &[&str]) -> Command {
        let mut tool = Command::new(TOOL);
        tool.arg(command).arg("--scene").arg(&self.path).args(extra);
        tool
    }

    /// Играет сцену в папку `name`; `None` — видеокарты нет и пропуск разрешён.
    fn play(&self, name: &str, extra: &[&str]) -> Option<Run> {
        let directory = self.scratch.path().join(name);
        let output = self
            .tool("play", extra)
            .arg("--run-dir")
            .arg(&directory)
            .output()
            .expect("инструмент запускается");
        let errors = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() && errors.contains("видеокарта не поднялась") && gpu_skip_allowed()
        {
            eprintln!("ПРОПУСК: нет GPU");
            return None;
        }
        assert!(output.status.success(), "play {name}: {errors}");
        Some(Run {
            summary: serde_json::from_slice(&output.stdout).expect("итог — JSON"),
            directory,
        })
    }
}

struct Run {
    directory: PathBuf,
    summary: Value,
}

impl Run {
    fn lines(&self, file: &str) -> Vec<Value> {
        json_lines(&self.directory.join(file))
    }

    /// Журнал приложения по порядку событий (строки в файле лежат пачками).
    fn journal(&self) -> Vec<Value> {
        let mut lines = self.lines(JOURNAL);
        lines.sort_by_key(|line| line["n"].as_u64());
        lines
    }

    /// Действия человека и агента: (имя, происхождение, метка кадра, после которого совершено).
    fn actions(&self) -> Vec<(String, String, Option<i64>)> {
        self.journal()
            .iter()
            .filter(|line| line["origin"].is_string() && line["k"] == "action")
            .map(|line| {
                (
                    line["action"].as_str().unwrap().to_owned(),
                    line["origin"].as_str().unwrap().to_owned(),
                    line["after"]["sensor_ns"].as_i64(),
                )
            })
            .collect()
    }

    /// Кадры материала, дошедшие до приложения: (метка на часах ПК, метка в сцене).
    fn material(&self) -> Vec<(i64, i64)> {
        self.lines("replay.jsonl")
            .iter()
            .filter(|line| line["kind"] == "frame" && line["repeat"].is_null() && line["outcome"] == "delivered")
            .map(|line| (line["pc_ns"].as_i64().unwrap(), line["scene_ns"].as_i64().unwrap()))
            .collect()
    }

    /// Те же действия, но кадр назван его меткой в сцене.
    fn actions_on_scene_frames(&self) -> Vec<(String, i64)> {
        let material = self.material();
        self.actions()
            .into_iter()
            .filter(|(_, origin, _)| origin == "recorded")
            .map(|(name, _, after)| {
                let frame = material.iter().find(|(pc_ns, _)| Some(*pc_ns) == after);
                (name, frame.expect("действие стоит после кадра материала").1)
            })
            .collect()
    }
}

/// Сверяет две папки той же командой, что агент.
fn assert_same(first: &Path, second: &Path) {
    let output = Command::new(TOOL)
        .arg("compare")
        .arg(first)
        .arg(second)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    assert_eq!(report["verdict"], "match", "{report:#}");
    assert_eq!(output.status.code(), Some(0));
    let compared = |name: &str| {
        report["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["name"] == name)
            .and_then(|file| file["left_lines"].as_u64())
            .unwrap_or(0)
    };
    // «Совпали» обязано значить «было что сравнивать».
    assert!(compared("screen-sums.jsonl") > 30, "{report:#}");
    assert!(compared(JOURNAL) > 100, "{report:#}");
}

/// Шестьдесят кадров и смена камеры посередине: запуск потока, вторая линза, запись видео — всё, что бывает в сцене.
fn busy_acts() -> Vec<SyntheticAct> {
    vec![
        SyntheticAct::Frames(40),
        SyntheticAct::SwitchCamera {
            camera: "3",
            cause: InterruptionCause::CameraSwitched,
            unrecorded_frames: 0,
        },
        SyntheticAct::Frames(30),
    ]
}

#[test]
fn a_repeated_video_run_is_identical_under_load_with_cold_shaders_and_a_slow_disk() {
    let _turn = gpu_turn();
    let scene = scene(
        "stepped-verify",
        busy_acts(),
        &[Act(12, bias(1.0)), Act(20, point()), Act(39, ultra_wide())],
    );
    let Some(run) = scene.play("probe", &[]) else { return };
    // Прогон настоящий: запись шла, картинки разные, все действия совершены.
    let sums = run.lines("video-sums.jsonl");
    let distinct: std::collections::BTreeSet<u64> = sums.iter().map(|line| line["sum"].as_u64().unwrap()).collect();
    assert!(distinct.len() > 40, "разных картинок в файле: {}", distinct.len());
    assert_eq!(run.summary["steps"]["frames"], 70, "{}", run.summary);
    assert_eq!(run.summary["steps"]["human_actions"], 3, "{}", run.summary);

    let out = scene.scratch.path().join("verify");
    let output = scene
        .tool("verify", &["--interference", "all"])
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    assert_eq!(output.status.code(), Some(0), "{report:#}");
    assert_same(&out.join("a"), &out.join("b"));
    // Прогон без помех из прошлого процесса — тот же.
    assert_same(&run.directory, &out.join("b"));
}

#[test]
fn a_photo_run_does_not_depend_on_the_pace_or_on_stopping_after_every_frame() {
    let _turn = gpu_turn();
    let scene = scene(
        "stepped-pace",
        vec![SyntheticAct::Frames(50)],
        &[Act(10, bias(-1.0)), Act(30, bias(0.5))],
    );
    let photo = ["--mode", "photo"];
    let Some(fast) = scene.play("fast", &photo) else { return };
    let paced = scene.play("paced", &["--mode", "photo", "--pace", "life"]).unwrap();
    // Темп настоящий: 50 кадров при 60 к/с не проходят быстрее, чем их снимали.
    assert!(
        paced.summary["speed"]["material_s"].as_f64().unwrap() > 0.75,
        "{}",
        paced.summary
    );
    assert_same(&fast.directory, &paced.directory);

    let by_frame = scene.scratch.path().join("by-frame");
    let mut session = scene
        .tool("steps", &photo)
        .arg("--run-dir")
        .arg(&by_frame)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut agent = Agent::connect(&by_frame.join("control.sock"));
    for frame in 1..=50 {
        let reply = agent.say("play 1");
        assert_eq!(reply["report"]["steps"]["frames"], frame, "{reply}");
    }
    assert_eq!(agent.say("play rest")["report"]["finished"], true);
    assert_eq!(agent.say("finish")["ok"], true);
    assert!(session.wait().unwrap().success());
    assert_same(&fast.directory, &by_frame);
}

#[test]
fn recorded_actions_land_on_their_frames_and_in_their_order() {
    let _turn = gpu_turn();
    let named = |acts: &[(&str, i64)]| -> Vec<(String, i64)> {
        acts.iter()
            .map(|(name, frame)| ((*name).to_owned(), stamp(*frame)))
            .collect()
    };
    let frames = || vec![SyntheticAct::Frames(40)];
    // Два действия на одном кадре: порядок в журнале прогона — записанный, в обе стороны.
    let one = scene(
        "stepped-order-a",
        frames(),
        &[Act(15, bias(1.0)), Act(15, point()), Act(25, bias(0.0))],
    );
    let Some(run) = one.play("run", &[]) else { return };
    assert_eq!(
        run.actions_on_scene_frames(),
        named(&[("exposure_bias", 15), ("metering_point", 15), ("exposure_bias", 25)])
    );
    let other = scene("stepped-order-b", frames(), &[Act(15, point()), Act(15, bias(1.0))]);
    let run = other.play("run", &[]).unwrap();
    assert_eq!(
        run.actions_on_scene_frames(),
        named(&[("metering_point", 15), ("exposure_bias", 15)])
    );

    // Названный вид отключается, остальные стоят где стояли; без человека — ни одного.
    let without = one.play("without", &["--actions", "without=exposure_bias"]).unwrap();
    assert_eq!(without.actions_on_scene_frames(), named(&[("metering_point", 15)]));
    let nobody = one.play("nobody", &["--actions", "none"]).unwrap();
    assert_eq!(nobody.actions_on_scene_frames(), []);

    // Отрезок с кадра 20: сделанное раньше совершается в подготовке, в журнал материала не попадает.
    let tail = one.play("tail", &["--frames", "20..39"]).unwrap();
    assert_eq!(tail.actions_on_scene_frames(), named(&[("exposure_bias", 25)]));
    let prepared: Vec<&Value> = tail.summary["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|action| action["before_frame"].is_null())
        .map(|action| &action["kind"])
        .collect();
    assert_eq!(prepared, ["exposure_bias", "metering_point"]);
    // Поправка из прошлого действует с первого кадра отрезка.
    let held = tail
        .journal()
        .into_iter()
        .find(|line| line["action"] == "exposure_bias" && line["cause"] == "journal_file_start")
        .expect("состояние на начало журнала");
    assert_eq!(held["ev"], 1.0, "{held}");
}

#[test]
fn an_agent_setting_is_named_in_the_journal_and_changes_the_run() {
    let _turn = gpu_turn();
    let scene = scene("stepped-set", vec![SyntheticAct::Frames(40)], &[]);
    let Some(plain) = scene.play("plain", &[]) else { return };
    let changed = scene.play("changed", &["--set", "video.resolution=\"p1080\""]).unwrap();
    let agent_changes = |run: &Run| -> Vec<Value> {
        run.journal()
            .into_iter()
            .filter(|line| line["k"] == "settings_change" && line["origin"] == "agent")
            .map(|line| line["changes"].clone())
            .collect()
    };
    assert_eq!(agent_changes(&plain), Vec::<Value>::new());
    assert_eq!(
        agent_changes(&changed),
        [json!([{"path": "video.resolution", "value": "p1080"}])]
    );
    let size = |run: &Run| {
        let first = run.lines("video-sums.jsonl")[0].clone();
        (first["width"].as_u64().unwrap(), first["height"].as_u64().unwrap())
    };
    assert_eq!(size(&changed), (1920, 1080));
    assert_ne!(
        size(&plain),
        size(&changed),
        "умолчание сменилось: тесту нужно другое значение"
    );
    // Разные настройки — разные прогоны: сравнивать их нельзя.
    let compared = Command::new(TOOL)
        .arg("compare")
        .arg(&plain.directory)
        .arg(&changed.directory)
        .output()
        .unwrap();
    assert_eq!(compared.status.code(), Some(2));
    // Неизвестный путь — отказ, а не прогон без правки.
    let refused = scene
        .tool("play", &["--set", "video.no_such=1"])
        .arg("--run-dir")
        .arg(scene.scratch.path().join("refused"))
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("video.no_such"));
}

#[test]
fn a_hole_in_the_scene_stays_a_hole_in_the_same_place() {
    let _turn = gpu_turn();
    const LOST: u32 = 3;
    let scene = scene(
        "stepped-hole",
        vec![
            SyntheticAct::Frames(25),
            SyntheticAct::CameraLoss(NonZeroU32::new(LOST).unwrap()),
            SyntheticAct::Frames(25),
        ],
        &[],
    );
    let Some(run) = scene.play("run", &[]) else { return };
    // Приложение увидело ровно записанные кадры, с записанными промежутками.
    let recorded: Vec<i64> = scene
        .truth
        .frames_of(SceneStream::Main)
        .iter()
        .map(|frame| frame.header.frame.sensor_timestamp.as_nanos())
        .collect();
    let steps = |stamps: &[i64]| stamps.windows(2).map(|pair| pair[1] - pair[0]).collect::<Vec<i64>>();
    let journal = run.journal();
    let first_material = run.material()[0].0;
    let seen: Vec<&Value> = journal
        .iter()
        .filter(|line| line["k"] == "camera_frame" && line["sensor_ns"].as_i64() >= Some(first_material))
        .collect();
    let stamps: Vec<i64> = seen.iter().map(|line| line["sensor_ns"].as_i64().unwrap()).collect();
    assert_eq!(steps(&stamps), steps(&recorded));
    // И дыра среди них есть, на своём кадре: между 25-м и 26-м кадром прошло LOST + 1 периодов.
    let holes: Vec<(usize, i64)> = steps(&stamps)
        .into_iter()
        .map(|step| step / FRAME_PERIOD_NS)
        .enumerate()
        .filter(|(_, periods)| *periods != 1)
        .collect();
    assert_eq!(holes, [(24, i64::from(LOST) + 1)]);
    // Проигрыватель назвал потерю: она записанная, а не случившаяся на ПК.
    let named: Vec<Value> = run
        .lines("replay.jsonl")
        .into_iter()
        .filter(|line| line["kind"] == "gap")
        .collect();
    assert_eq!(named.len(), 1, "{named:?}");
    assert!(
        named[0].to_string().contains(&format!("\"frames\":{LOST}")),
        "{named:?}"
    );
}

/// Агент по сокету сеанса: строка — ответ.
struct Agent {
    replies: BufReader<UnixStream>,
}

impl Agent {
    fn connect(socket: &Path) -> Self {
        let stream = poll_until(Duration::from_secs(60), Duration::from_millis(50), || {
            UnixStream::connect(socket).ok()
        })
        .expect("сеанс открыл сокет");
        Self {
            replies: BufReader::new(stream),
        }
    }

    fn say(&mut self, line: &str) -> Value {
        writeln!(self.replies.get_mut(), "{line}").unwrap();
        let mut reply = String::new();
        self.replies.read_line(&mut reply).unwrap();
        serde_json::from_str(&reply).expect("ответ — JSON")
    }
}
