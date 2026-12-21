//! Бинарь `scene-inputs-report`: отчёт для приёмки и код выхода.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod support;

use std::process::{Command, Output};

use support::journal::record_scene_journal;
use support::{SceneFinish, TestDir, sequence_of, write_scene};

fn run_report(arguments: &[&std::path::Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scene-inputs-report"))
        .args(arguments)
        .output()
        .expect("бинарь запускается")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("отчёт в UTF-8")
}

#[test]
fn report_prints_every_action_with_its_frame_and_exits_with_zero() {
    let work = TestDir::new("report-source");
    let text = record_scene_journal(work.path());
    let dir = TestDir::new("report-ok");
    let scene = dir.join("scene");
    write_scene(&scene, SceneFinish::ClosedWithJournal(&text));

    let output = run_report(&[&scene]);
    let report = stdout_of(&output);

    assert_eq!(
        output.status.code(),
        Some(0),
        "{report}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(report.contains("Сцена: 20261221-inputs"), "{report}");
    assert!(report.contains("ревизия сборки: abc123"), "{report}");
    assert!(report.contains("сцена закрыта"), "{report}");
    assert!(
        report.contains("app-settings") && report.contains("сверено с печатью манифеста"),
        "{report}"
    );
    assert!(report.contains("Журнал: схема 3"), "{report}");
    assert!(report.contains("Дыры в номерах n: нет"), "{report}");
    // Действие человека называет кадр: начало записи на кадре 2 в разгоне, поправка EV (владелец назвал кадр 4).
    let record_start = report
        .lines()
        .find(|line| line.contains("n=") && line.contains("record_start"))
        .unwrap_or_else(|| panic!("record_start не напечатан:\n{report}"));
    assert!(
        record_start.contains(&format!("кадр main #2 seq={}", sequence_of(2))) && record_start.contains("разгон"),
        "{record_start}"
    );
    let exposure_bias = report
        .lines()
        .find(|line| line.contains("n=") && line.contains("exposure_bias") && line.contains("#4"))
        .unwrap_or_else(|| panic!("exposure_bias на кадре 4 не напечатан:\n{report}"));
    assert!(
        exposure_bias.contains("полезная часть") && exposure_bias.contains("кадр назвал владелец"),
        "{exposure_bias}"
    );
    // Состояние в силе и счётчики видов.
    let in_force = report
        .split("Состояние в силе")
        .nth(1)
        .expect("раздел состояния в силе");
    assert!(
        in_force.contains("settings_state") && in_force.contains("exposure_bias"),
        "{in_force}"
    );
    assert!(report.contains("Записей settings_change: 1"), "{report}");
    assert!(report.contains("Записей settings_state: 1"), "{report}");
    assert!(report.contains("Записей sensor_delivery: 1"), "{report}");
    // Кадра нет в сцене — прямо, с ключом.
    assert!(report.contains("кадра нет в сцене"), "{report}");
}

#[test]
fn report_of_a_scene_without_inputs_still_exits_with_zero_and_says_why() {
    let dir = TestDir::new("report-no-journal");
    let scene = dir.join("scene");
    write_scene(&scene, SceneFinish::ClosedWithoutJournal);

    let output = run_report(&[&scene]);
    let report = stdout_of(&output);

    assert_eq!(output.status.code(), Some(0), "{report}");
    assert!(
        report.contains("Журнала нет: приложение записало при закрытии: журнал выключен в настройках"),
        "{report}"
    );
}

#[test]
fn report_exits_with_a_failure_for_an_unreadable_journal_and_for_an_unreadable_directory() {
    let dir = TestDir::new("report-broken");
    let scene = dir.join("scene");
    write_scene(
        &scene,
        SceneFinish::ClosedWithJournal("{\"k\":\"header\"}\n{\"k\":\"footer\"}\n"),
    );
    let output = run_report(&[&scene]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout_of(&output).contains("Журнал НЕ ЧИТАЕТСЯ"),
        "{}",
        stdout_of(&output)
    );

    let nothing = run_report(&[&dir.join("нет-такого-каталога")]);
    assert_eq!(nothing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&nothing.stderr).contains("прочитать нельзя"));

    let empty_directory = run_report(&[dir.path()]);
    assert_eq!(empty_directory.status.code(), Some(1), "каталог без сцены");

    let no_arguments = run_report(&[]);
    assert_eq!(no_arguments.status.code(), Some(2));
}
