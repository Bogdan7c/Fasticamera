//! Пошаговые прогоны сцены целиком, отдельными процессами, как их запускает агент: повторяются побитово, от темпа и
//! помех не зависят, действия человека и правки агента стоят на своих местах, дыра сцены остаётся дырой.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::num::NonZeroU32;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use raw_series::InterruptionCause;
use raw_series::scene::SceneStream;
use raw_series::scene::synthetic::SyntheticAct;
use serde_json::{Value, json};
use support::stepped::{FRAME_PERIOD_NS, Run, Scene, TOOL, assert_same, stamp};
use support::{gpu_turn, poll_until};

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

fn scene(label: &str, acts: Vec<SyntheticAct>, human: &[Act]) -> Scene {
    Scene::write(label, acts, journal(human))
}

/// Действия человека и агента: (имя, происхождение, метка кадра, после которого совершено).
fn actions(run: &Run) -> Vec<(String, String, Option<i64>)> {
    run.journal()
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

/// Те же действия, но кадр назван его меткой в сцене.
fn actions_on_scene_frames(run: &Run) -> Vec<(String, i64)> {
    let material = run.material();
    actions(run)
        .into_iter()
        .filter(|(_, origin, _)| origin == "recorded")
        .map(|(name, _, after)| {
            let frame = material.iter().find(|(pc_ns, _)| Some(*pc_ns) == after);
            (name, frame.expect("действие стоит после кадра материала").1)
        })
        .collect()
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
        actions_on_scene_frames(&run),
        named(&[("exposure_bias", 15), ("metering_point", 15), ("exposure_bias", 25)])
    );
    let other = scene("stepped-order-b", frames(), &[Act(15, point()), Act(15, bias(1.0))]);
    let run = other.play("run", &[]).unwrap();
    assert_eq!(
        actions_on_scene_frames(&run),
        named(&[("metering_point", 15), ("exposure_bias", 15)])
    );

    // Названный вид отключается, остальные стоят где стояли; без человека — ни одного.
    let without = one.play("without", &["--actions", "without=exposure_bias"]).unwrap();
    assert_eq!(actions_on_scene_frames(&without), named(&[("metering_point", 15)]));
    let nobody = one.play("nobody", &["--actions", "none"]).unwrap();
    assert_eq!(actions_on_scene_frames(&nobody), []);

    // Отрезок с кадра 20: сделанное раньше совершается в подготовке, в журнал материала не попадает.
    let tail = one.play("tail", &["--frames", "20..39"]).unwrap();
    assert_eq!(actions_on_scene_frames(&tail), named(&[("exposure_bias", 25)]));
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

#[test]
fn the_memory_of_the_algorithms_starts_anew_on_the_first_frame_of_the_scene() {
    let _turn = gpu_turn();
    let scene = scene("stepped-start", vec![SyntheticAct::Frames(20)], &[]);
    let Some(run) = scene.play("run", &["--record", "scene"]) else {
        return;
    };
    let first_material = run.material()[0].0;
    let journal = run.journal();
    // Те же сбросы, что телефон делает на старте сцены (E99): до первого кадра материала порт показывал стоп-кадры.
    let reset: BTreeMap<&str, i64> = journal
        .iter()
        .filter(|line| line["event"] == "memory_reset" && line["cause"] == "scene_start")
        .map(|line| (line["owner"].as_str().unwrap(), line["sensor_ns"].as_i64().unwrap()))
        .collect();
    for owner in ["stabilizer_long_memory", "denoise_history", "alignment_reference"] {
        assert_eq!(reset.get(owner), Some(&first_material), "{owner}: {reset:?}");
    }
    // Стабилизатор начинает сцену без прошлого кадра, как на телефоне.
    let first_push = journal
        .iter()
        .find(|line| line["k"] == "stab_input" && line["sensor_ns"].as_i64() == Some(first_material))
        .expect("первый кадр материала подан стабилизатору");
    assert_eq!(first_push["push"]["step_dt_ns"], 0, "{first_push}");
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
