//! Командная строка: ошибки различимы и по сообщению, и по коду выхода; настоящий запуск пишет оба файла.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::path::PathBuf;
use std::process::Command;

use common::*;
use motion_calibration::cli::{CliCommand, UsageError, parse_args};

fn arguments(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_motion-measure"))
}

/// Серия, индекс и профиль на диске; возвращает аргументы запуска.
struct Workspace {
    dir: TestDir,
}

impl Workspace {
    fn new(label: &str, camera_in_index: &str) -> Self {
        let dir = TestDir::new(label);
        let mut scenario = Scenario::new("series_a", "handheld_synthetic");
        scenario.frames = 4;
        write_series(dir.path(), &scenario);
        let index = format!(
            "series_id\tscene\tcamera\tkind\tiso\texposure_ns\nseries_a\thandheld_synthetic\t{camera_in_index}\tfull_frame\t100\t5000000\n"
        );
        std::fs::write(dir.path().join("INDEX.tsv"), index).unwrap();
        let profile = profile("absent");
        std::fs::write(
            dir.path().join("profile.json"),
            serde_json::to_string(&profile_json(&profile)).unwrap(),
        )
        .unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn run(&self, extra: &[&str]) -> std::process::Output {
        let mut command = binary();
        command
            .arg("analyze")
            .arg("--series-root")
            .arg(self.dir.path())
            .arg("--index")
            .arg(self.path("INDEX.tsv"))
            .arg("--profile")
            .arg(self.path("profile.json"))
            .arg("--out-json")
            .arg(self.path("out.json"))
            .arg("--out-markdown")
            .arg(self.path("out.md"))
            .args(extra);
        command.output().expect("запуск motion-measure")
    }
}

fn profile_json(profile: &camera_motion::DeviceMotionProfile) -> serde_json::Value {
    serde_json::to_value(profile).expect("профиль в JSON")
}

#[test]
fn unknown_argument_missing_value_and_missing_required_are_told_apart() {
    assert!(matches!(
        parse_args(&arguments(&["analyze", "--nonsense"])),
        Err(UsageError::UnknownArgument { .. })
    ));
    assert!(matches!(
        parse_args(&arguments(&["analyze", "--series-root"])),
        Err(UsageError::MissingValue { .. })
    ));
    assert!(matches!(
        parse_args(&arguments(&["analyze", "--series-root", "a", "--index", "b"])),
        Err(UsageError::MissingRequired { argument: "--profile" })
    ));
    assert!(matches!(parse_args(&arguments(&["--help"])), Ok(CliCommand::Help)));
    assert!(matches!(
        parse_args(&arguments(&[])),
        Err(UsageError::UnknownCommand { given: None })
    ));
    assert!(matches!(
        parse_args(&arguments(&["analyze", "--clock-scan-ms", "5:1:1"])),
        Err(UsageError::BadValue { .. })
    ));
}

#[test]
fn the_binary_writes_both_reports_for_real_series() {
    let workspace = Workspace::new("ok", "2");
    let output = workspace.run(&["--scene", "handheld"]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(workspace.path("out.json")).unwrap()).unwrap();
    assert_eq!(json["series"][0]["series_id"], "series_a");
    assert_eq!(json["series"][0]["pairs"]["adjacent"], 3);
    assert!(
        json["series"][0].get("pair_details").is_none(),
        "без --pairs-detail пары в отчёт не идут"
    );
    let markdown = std::fs::read_to_string(workspace.path("out.md")).unwrap();
    assert!(markdown.contains("series_a"), "{markdown}");
    assert!(
        !markdown.contains("NaN") && !markdown.contains("inf"),
        "нечисла в отчёте: {markdown}"
    );
}

#[test]
fn pair_details_appear_only_on_request() {
    let workspace = Workspace::new("details", "2");
    assert!(workspace.run(&["--pairs-detail", "--max-pairs", "2"]).status.success());
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(workspace.path("out.json")).unwrap()).unwrap();
    assert_eq!(json["series"][0]["pair_details"].as_array().unwrap().len(), 2);
    assert_eq!(json["series"][0]["pairs"]["left_out_by_limit"], 1);
}

#[test]
fn exit_codes_distinguish_usage_missing_profile_and_unknown_camera() {
    let workspace = Workspace::new("codes", "2");
    // Неизвестный аргумент → 2.
    let output = binary().args(["analyze", "--bogus"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    // Профиля нет → 3.
    std::fs::remove_file(workspace.path("profile.json")).unwrap();
    let output = workspace.run(&[]);
    assert_eq!(
        output.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Камеры нет в профиле → 4.
    let other_camera = Workspace::new("codes-camera", "9");
    let output = other_camera.run(&[]);
    assert_eq!(
        output.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("камеры 9 нет в профиле"));
}
