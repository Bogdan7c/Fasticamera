//! Сверка целиком, процессами, как её зовёт агент: порт играет синтетическую сцену, «журнал телефона» получен из
//! этого же прогона переводом меток в часы сцены, и `reconcile --run` обязан сойтись, а подложенное расхождение —
//! назвать. Проверяется настоящий формат журнала и настоящие пары кадров из `replay.jsonl`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output};

use fasticamera_desktop::test_dirs::ScratchDir;
use raw_series::scene::synthetic::SyntheticAct;
use serde_json::Value;
use support::scene_app::json_lines;
use support::scenes::{SceneSpec, write_scene_from};
use support::{gpu_skip_allowed, gpu_turn};

const TOOL: &str = env!("CARGO_BIN_EXE_fasticamera-desktop");

fn tool(args: &[&str]) -> Output {
    Command::new(TOOL).args(args).output().expect("инструмент запускается")
}

/// Поля записей, в которых лежит метка времени.
const TIMESTAMP_FIELDS: [&str; 10] = [
    "sensor_ns",
    "measured_sensor_ns",
    "exposure_start_ns",
    "gyro_hwm_ns",
    "window_from_ns",
    "window_to_ns",
    "gap_from_ns",
    "gap_to_ns",
    "first_ns",
    "last_ns",
];

/// Часы прогона → часы сцены по `replay.jsonl`.
struct Clock {
    offsets: BTreeMap<i64, i64>,
    first_material_pc_ns: i64,
}

impl Clock {
    fn of_run(run: &Path) -> Self {
        let mut offsets = BTreeMap::new();
        let mut first_material_pc_ns = i64::MAX;
        for row in json_lines(&run.join("replay.jsonl")) {
            if row["kind"] != "frame" {
                continue;
            }
            let pc_ns = row["pc_ns"].as_i64().unwrap();
            offsets.insert(pc_ns, row["scene_ns"].as_i64().unwrap() - pc_ns);
            if row["repeat"].is_null() {
                first_material_pc_ns = first_material_pc_ns.min(pc_ns);
            }
        }
        Self {
            offsets,
            first_material_pc_ns,
        }
    }

    fn to_scene(&self, pc_ns: i64) -> i64 {
        let offset = self.offsets.range(..=pc_ns).next_back().or(self.offsets.iter().next());
        pc_ns + offset.expect("кадры поданы").1
    }

    /// Переводит метки строки в часы сцены. Поля названы поимённо: прочие `*_ns` — длительности.
    fn translate(&self, value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (name, field) in fields {
                    match field.as_i64() {
                        Some(ns) if TIMESTAMP_FIELDS.contains(&name.as_str()) => {
                            *field = Value::from(self.to_scene(ns))
                        }
                        _ => self.translate(field),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.translate(item)),
            _ => {}
        }
    }
}

/// Делает из журнала прогона журнал телефона: записи стоп-кадров подготовки телефон не писал бы, метки — сцены.
fn phone_journal_from(run: &Path) -> Vec<Value> {
    let clock = Clock::of_run(run);
    let mut lines = json_lines(&run.join("run.journal.jsonl"));
    lines.retain(|line| {
        line["sensor_ns"]
            .as_i64()
            .is_none_or(|ns| ns >= clock.first_material_pc_ns || line["k"] == "processing_params")
    });
    for line in &mut lines {
        let before_material = line["sensor_ns"]
            .as_i64()
            .is_some_and(|ns| ns < clock.first_material_pc_ns);
        clock.translate(line);
        if before_material {
            line["sensor_ns"] = Value::from(clock.to_scene(clock.first_material_pc_ns) - 1);
        }
    }
    lines
}

fn write_journal(path: &Path, lines: &[Value]) {
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(path, text).expect("журнал телефона записан");
}

fn verdict(report: &Value, system: &str) -> Value {
    report["systems"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["system"] == system)
        .unwrap_or_else(|| panic!("нет системы {system}: {report}"))
        .clone()
}

#[test]
fn a_run_agrees_with_a_journal_of_itself_and_an_injected_difference_is_named() {
    let _turn = gpu_turn();
    let scratch = ScratchDir::new("reconcile-run").expect("папка");
    let scene = scratch.path().join("scene");
    let acts = vec![
        SyntheticAct::Frames(8),
        SyntheticAct::EndWarmUp,
        SyntheticAct::Frames(16),
    ];
    // Журнал входов без действий человека: прогону он нужен, а после прогона его заменит «журнал телефона».
    let spec = SceneSpec {
        journal: Some("{\"k\":\"header\",\"schema\":3}\n".to_owned()),
        ..SceneSpec::acts(acts)
    };
    write_scene_from(&scene, "reconcile", spec);
    let run = scratch.path().join("run");
    let (scene_text, run_text) = (scene.to_str().unwrap(), run.to_str().unwrap());
    let played = tool(&[
        "play",
        "--scene",
        scene_text,
        "--record",
        "scene",
        "--run-dir",
        run_text,
    ]);
    let errors = String::from_utf8_lossy(&played.stderr);
    if !played.status.success() && errors.contains("видеокарта не поднялась") && gpu_skip_allowed()
    {
        eprintln!("ПРОПУСК: нет GPU");
        return;
    }
    assert!(played.status.success(), "{errors}");

    let journal = std::fs::read_dir(&scene)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_str().unwrap().ends_with(".journal.jsonl"))
        .expect("в сцене есть журнал");
    let phone = phone_journal_from(&run);
    write_journal(&journal, &phone);
    let ready = ["reconcile", "--scene", scene_text, "--run", run_text];
    let reconcile_with = |extra: &[&str]| {
        let output = tool(&[&ready[..], extra].concat());
        let report: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
        (output.status.code(), report)
    };
    let (code, report) = reconcile_with(&[]);
    assert_eq!(code, Some(0), "{report:#}");
    // Пространственную чистку синтетический прогон не считает ни на одной стороне: это совпадение, а не пробел.
    assert_eq!(verdict(&report, "sums:denoise_spatial")["kind"], "not_run");
    assert_eq!(report["gaps"], Value::Array(Vec::new()));
    // Без записей об опоздании ответов у телефона «сошлось» сказать нельзя.
    let unanswered: Vec<Value> = phone
        .iter()
        .filter(|line| line["k"] != "answers_taken")
        .cloned()
        .collect();
    write_journal(&journal, &unanswered);
    let (code, report) = reconcile_with(&[]);
    assert_eq!(code, Some(2), "{report:#}");
    assert_eq!(report["outcome"], "partial");
    assert_eq!(report["gaps"][0]["what"], "опоздание ответов видеокарты", "{report:#}");
    write_journal(&journal, &phone);
    let misspelled = tool(&[&ready[..], &["--systems", "denoise,whtie"]].concat());
    assert_eq!(misspelled.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&misspelled.stderr).contains("«whtie»"));
    let reconcile = || reconcile_with(&["--systems", "denoise,white"]);

    let (code, report) = reconcile();
    assert_eq!(code, Some(0), "{report:#}");
    assert_eq!(report["paired_frames"], 24);
    for system in ["tempo", "denoise", "white"] {
        let one = verdict(&report, system);
        assert_eq!(one["kind"], "matched", "{one:#}");
        assert!(one["frames_compared"].as_u64().unwrap() >= 16, "{one:#}");
    }

    // Подкладываем телефону другое белое на одном кадре полезной части.
    let mut skewed = phone.clone();
    let changed = skewed
        .iter_mut()
        .filter(|line| line["k"] == "white_frame")
        .nth(18)
        .expect("белое пишется на каждом кадре");
    changed["applied"]["mired"] = Value::from(changed["applied"]["mired"].as_f64().unwrap() + 1.0);
    write_journal(&journal, &skewed);
    let (code, report) = reconcile();
    assert_eq!(code, Some(1), "{report:#}");
    let white = verdict(&report, "white");
    assert_eq!(
        (&white["kind"], &white["diverged_frames"]),
        (&Value::from("diverged"), &Value::from(1))
    );
    assert_eq!(white["fields"][0]["field"], "white_frame.applied.mired");
    assert!(white["first_diverged"].as_u64().unwrap() >= 8, "{white:#}");
    assert_eq!(verdict(&report, "denoise")["kind"], "matched");
}
