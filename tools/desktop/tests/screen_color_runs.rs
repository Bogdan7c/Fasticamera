//! Цвет экрана сцены доходит до конвейера порта (sim-11): сцена, записавшая Display P3, играется без окна в P3, хотя
//! поверхность без окна на этом ПК называет sRGB; сцена без записи играется как раньше.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в проверках падение — способ сообщить о провале"
)]

mod support;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use fasticamera_desktop::test_dirs::ScratchDir;
use serde_json::{Value, json};
use support::scene_app::json_lines;
use support::scenes::{SceneSpec, write_scene_from};
use support::{gpu_skip_allowed, gpu_turn};

const TOOL: &str = env!("CARGO_BIN_EXE_fasticamera-desktop");

/// Что сказал прогон: охват параметров кадров и цвет в записях `screen_color` и в отпечатке.
#[derive(Debug, PartialEq)]
struct RunColor {
    params_gamut: BTreeSet<String>,
    journal_color: BTreeSet<String>,
    fingerprint: Value,
}

/// Играет сцену с журналом `journal` в `scratch/name`; `None` — видеокарты нет и пропуск разрешён.
fn played_color(scratch: &Path, name: &str, journal: &[Value]) -> Option<RunColor> {
    let scene = scratch.join(format!("{name}-scene"));
    let spec = SceneSpec {
        journal: Some(journal.iter().map(|line| format!("{line}\n")).collect()),
        ..SceneSpec::plain(12)
    };
    write_scene_from(&scene, name, spec);
    let run = scratch.join(name);
    let output = Command::new(TOOL)
        .args(["play", "--scene"])
        .arg(&scene)
        .args(["--record", "scene", "--run-dir"])
        .arg(&run)
        .output()
        .expect("инструмент запускается");
    let errors = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && errors.contains("видеокарта не поднялась") && gpu_skip_allowed()
    {
        eprintln!("ПРОПУСК: нет GPU");
        return None;
    }
    assert!(output.status.success(), "{errors}");
    let lines = json_lines(&run.join("run.journal.jsonl"));
    let values_of = |kind: &str, field: &str| -> BTreeSet<String> {
        lines
            .iter()
            .filter(|line| line["k"] == kind)
            .map(|line| line[field].as_str().expect("строка").to_owned())
            .collect()
    };
    let fingerprint: Value =
        serde_json::from_str(&std::fs::read_to_string(run.join("fingerprint.json")).expect("отпечаток")).unwrap();
    Some(RunColor {
        params_gamut: values_of("processing_params", "gamut"),
        journal_color: values_of("screen_color", "color_space"),
        fingerprint: fingerprint["settings"]["screen_color"].clone(),
    })
}

#[test]
fn a_scene_that_recorded_display_p3_is_computed_in_p3_and_an_old_scene_as_before() {
    let _turn = gpu_turn();
    let scratch = ScratchDir::new("screen-color").expect("папка");
    let header = json!({"k": "header", "schema": 3});
    let phone = json!({
        "t": 1, "n": 1, "k": "screen_color", "seq": 1, "sensor_ns": 5_000_000_000_i64,
        "color_space": "display_p3", "cause": "journal_file_start",
    });
    let Some(recorded) = played_color(scratch.path(), "p3", &[header.clone(), phone]) else {
        return;
    };
    let old = played_color(scratch.path(), "old", &[header]).expect("видеокарта уже есть");
    let one = |value: &str| BTreeSet::from([value.to_owned()]);
    assert_eq!(
        recorded,
        RunColor {
            params_gamut: one("display_p3"),
            journal_color: one("display_p3"),
            fingerprint: json!("display_p3"),
        }
    );
    assert_eq!(
        old,
        RunColor {
            params_gamut: one("srgb"),
            journal_color: one("srgb"),
            fingerprint: Value::Null,
        }
    );
}
