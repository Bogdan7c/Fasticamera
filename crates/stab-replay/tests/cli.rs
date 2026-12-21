//! Командная строка `stab-replay` целиком: настоящий исполняемый файл, файлы журнала на диске, коды выхода и
//! вывод. Журнал строится так же, как в `replay_journal.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use common::motion::{Shot, handheld_with_flicks, main_camera_geometry};
use common::recorder::{Recording, Scenario, record};
use common::tamper::{edit_first, join};
use frame_journal::record::StabConfigReason;
use serde_json::{Value, json};
use video_stabilization::ALGORITHM_VERSION;

fn recording() -> &'static Recording {
    static RECORDING: OnceLock<Recording> = OnceLock::new();
    RECORDING.get_or_init(|| {
        let gyro = handheld_with_flicks();
        let scenario = Scenario::action();
        let shot = Shot {
            gyro: &gyro,
            geometry: main_camera_geometry(),
            initial_up_in_device: scenario.initial_up_in_device,
        };
        record(scenario, &shot)
    })
}

/// Рабочий каталог теста: свой на каждый тест, удаляется при выходе из области видимости.
struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("stab-replay-cli-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write_journal(&self, lines: &[String]) -> PathBuf {
        let path = self.file("run.journal.jsonl");
        std::fs::write(&path, join(lines)).unwrap();
        path
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stab-replay"))
        .args(args)
        .output()
        .expect("исполняемый файл запускается")
}

fn closed_lines() -> Vec<String> {
    let mut lines = recording().journal_lines(0);
    lines.push(Recording::footer_line());
    lines
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn path_str(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn a_matching_journal_exits_zero_and_prints_the_machine_report() {
    let dir = Workdir::new("match");
    let journal = dir.write_journal(&closed_lines());
    let output = run(&[path_str(&journal), "--json", "--tolerances", "exact"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
    let report: Value = serde_json::from_str(&stdout_of(&output)).expect("--json печатает JSON");
    assert_eq!(report["schema"], 1);
    assert_eq!(report["verdict"], "match");
    assert_eq!(report["exit_code"], 0);
    let instance = &report["instances"][0];
    assert_eq!(instance["frames"]["compared"], 600);
    assert_eq!(instance["frames"]["mismatched"], 0);
    assert_eq!(instance["start"], "instance_start");
    assert_eq!(report["journal"]["footer_present"], true);
}

#[test]
fn the_text_report_names_the_first_comparable_frame_and_the_verdict() {
    let dir = Workdir::new("text");
    let journal = dir.write_journal(&closed_lines());
    let output = run(&[path_str(&journal)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
    let text = stdout_of(&output);
    assert!(text.contains("совпало в допуске"), "{text}");
    assert!(text.contains("первый сравнимый кадр: id 0"), "{text}");
    assert!(text.contains("сравнено 600"), "{text}");
}

#[test]
fn a_mismatch_exits_one_and_names_the_worst_frame() {
    let dir = Workdir::new("mismatch");
    let mut lines = closed_lines();
    edit_first(
        &mut lines,
        |line| line["k"] == "stab_frame" && line["frame_id"] == 400,
        |line| line["auto_zoom"] = json!(line["auto_zoom"].as_f64().unwrap() + 0.01),
    );
    let journal = dir.write_journal(&lines);
    let output = run(&[path_str(&journal)]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout_of(&output);
    assert!(text.contains("НЕ совпало"), "{text}");
    assert!(text.contains("кадр 400"), "{text}");
}

#[test]
fn an_unusable_journal_exits_two_with_a_clear_reason() {
    let dir = Workdir::new("unusable");
    let mut lines = closed_lines();
    lines[1] = recording().config_line(StabConfigReason::Created, ALGORITHM_VERSION + 1);
    let journal = dir.write_journal(&lines);
    let output = run(&[path_str(&journal)]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr_of(&output).contains("другой версии стабилизатора"),
        "{}",
        stderr_of(&output)
    );

    let missing = dir.file("нет-такого.jsonl");
    let output = run(&[path_str(&missing)]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr_of(&output).contains("не удалось прочитать журнал"),
        "{}",
        stderr_of(&output)
    );

    let output = run(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr_of(&output).contains("использование"), "{}", stderr_of(&output));
}

#[test]
fn a_journal_of_an_unknown_schema_exits_three_naming_the_schema() {
    let dir = Workdir::new("schema");
    let mut lines = closed_lines();
    lines[0] = lines[0].replace(r#""schema":1"#, r#""schema":4"#);
    assert!(
        lines[0].contains(r#""schema":4"#),
        "заголовок тестового журнала переписан"
    );
    let journal = dir.write_journal(&lines);

    let output = run(&[path_str(&journal)]);

    assert_eq!(output.status.code(), Some(3));
    let message = stderr_of(&output);
    assert!(message.contains("схема журнала не поддерживается: 4"), "{message}");
    assert!(stdout_of(&output).is_empty(), "отчёта нет: повторять нечем");

    // Те же данные известной схемы повторяются как обычно.
    let mut known = closed_lines();
    known[0] = known[0].replace(r#""schema":1"#, r#""schema":3"#);
    let output = run(&[path_str(&dir.write_journal(&known))]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
}

#[test]
fn an_incomplete_input_exits_two_not_one() {
    let dir = Workdir::new("incomplete");
    let mut lines = closed_lines();
    lines.insert(
        lines.len() - 1,
        r#"{"t":9000000000,"k":"event","event":"journal_records_lost","count":9,"lane":"stabilization"}"#.to_owned(),
    );
    let journal = dir.write_journal(&lines);
    let output = run(&[path_str(&journal)]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stdout_of(&output).contains("ВХОД ЖУРНАЛА НЕПОЛОН"),
        "{}",
        stdout_of(&output)
    );
}

#[test]
fn tuning_writes_both_rows_per_frame_and_exits_zero() {
    let dir = Workdir::new("tune");
    let journal = dir.write_journal(&closed_lines());
    let overrides = dir.file("override.json");
    std::fs::write(&overrides, r#"{"crops":{"action":1.3}}"#).unwrap();
    let rows_path = dir.file("rows.jsonl");
    let output = run(&[
        path_str(&journal),
        "--spec-override",
        path_str(&overrides),
        "--frames-out",
        path_str(&rows_path),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
    let rows: Vec<Value> = std::fs::read_to_string(&rows_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 600);
    let row = rows.iter().find(|row| row["frame_id"] == 400).unwrap();
    let journal_crop = row["journal"]["crop_scale"].as_f64().unwrap();
    let replay_crop = row["replay"]["crop_scale"].as_f64().unwrap();
    assert!(replay_crop > journal_crop + 0.05, "{journal_crop} против {replay_crop}");
    assert_eq!(row["comparable"], true);
}

#[test]
fn tolerances_come_from_a_file_and_typos_are_refused() {
    let dir = Workdir::new("tolerances");
    let journal = dir.write_journal(&closed_lines());
    let tolerances = dir.file("tolerances.json");
    std::fs::write(&tolerances, r#"{"pixels":0.5}"#).unwrap();
    let output = run(&[path_str(&journal), "--tolerances", path_str(&tolerances), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
    let report: Value = serde_json::from_str(&stdout_of(&output)).unwrap();
    assert_eq!(report["tolerances"]["pixels"], 0.5);
    assert_eq!(
        report["tolerances"]["angle_rad"], 1e-7,
        "остальные допуски — по умолчанию"
    );

    std::fs::write(&tolerances, r#"{"pixles":0.5}"#).unwrap();
    let output = run(&[path_str(&journal), "--tolerances", path_str(&tolerances)]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn an_unknown_instance_exits_two() {
    let dir = Workdir::new("instance");
    let journal = dir.write_journal(&closed_lines());
    let output = run(&[path_str(&journal), "--instance", "9"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr_of(&output).contains("нет экземпляра стабилизатора 9"),
        "{}",
        stderr_of(&output)
    );
    let output = run(&[path_str(&journal), "--instance", "1", "--tolerances", "exact"]);
    assert_eq!(output.status.code(), Some(0));
}
