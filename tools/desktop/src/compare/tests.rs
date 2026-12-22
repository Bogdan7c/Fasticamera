#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Проверки сравнителя на настоящих папках прогона: итог, место расхождения и честный отказ.

use std::num::NonZeroUsize;
use std::path::Path;

use serde_json::{Value, json};

use super::*;
use crate::test_dirs::ScratchDir;

const OPTIONS: CompareOptions = CompareOptions {
    listed_divergences: 4,
    reorder_window: NonZeroUsize::new(8).unwrap(),
};
const JOURNAL: &str = "scene.journal.jsonl";

fn write_lines(folder: &Path, name: &str, lines: &[Value]) {
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(folder.join(name), text).unwrap();
}

fn journal(cpu_ns: u64, slot: u32) -> Vec<Value> {
    vec![
        json!({"k": "header", "schema": 3, "started_ns": 1, "started_unix_ms": cpu_ns}),
        json!({"t": 10, "n": 1, "k": "video_step", "seq": 5, "slot": slot, "wait_ns": cpu_ns, "cpu_ns": cpu_ns}),
        json!({"t": 11, "n": 2, "k": "screen_tick", "tick": 1, "shown_seq": 5}),
        json!({"k": "footer", "ended_ns": 20, "records_lost": 0}),
    ]
}

/// Папка прогона; `cpu_ns` — значение замеров, у платформы и проигрывателя в строках есть путь самой папки.
fn run(label: &str, cpu_ns: u64) -> ScratchDir {
    let folder = ScratchDir::new(label).unwrap();
    let path = folder.path();
    let fingerprint = RunFingerprint {
        scene: "scene-a".to_owned(),
        build: "abc".to_owned(),
        settings: json!({"denoise": true}),
        pace: Some(format!("pace-{cpu_ns}")),
    };
    std::fs::write(
        path.join(FINGERPRINT_FILE_NAME),
        serde_json::to_string(&fingerprint).unwrap(),
    )
    .unwrap();
    write_lines(path, JOURNAL, &journal(cpu_ns, 1));
    write_lines(
        path,
        VIDEO_SUMS_FILE_NAME,
        &[json!({"seq": 5, "pts_ns": 100, "sum": 42, "width": 4, "height": 2, "format": "rgba8"})],
    );
    write_lines(
        path,
        SCREEN_SUMS_FILE_NAME,
        &[json!({"tick": 1, "shown_seq": 5, "sum": 7, "width": 4, "height": 2, "format": "Bgra8"})],
    );
    write_lines(
        path,
        "platform-calls.jsonl",
        &[json!({"seq": 1, "t_ns": 9, "service": "media_store", "call": "publish",
                 "detail": format!("{}/IMG.JPG", path.display()), "outcome": "done"})],
    );
    write_lines(
        path,
        "replay.jsonl",
        &[json!({"t": 9, "kind": "frame", "recorded_sequence": 3, "lag_ms": cpu_ns, "outcome": "delivered"})],
    );
    folder
}

fn compare(left: &ScratchDir, right: &ScratchDir) -> CompareReport {
    compare_runs(left.path(), right.path(), OPTIONS)
}

#[test]
fn different_measurements_and_folders_still_match() {
    let report = compare(&run("cmp-a", 100), &run("cmp-b", 999));

    assert_eq!(report.verdict, Verdict::Match, "{report:?}");
    assert_eq!(report.verdict.exit_code(), 0);
    assert_eq!(report.files.len(), 5, "все файлы прогона сравнены: {:?}", report.files);
    assert_eq!(report.files[0].left_lines, 4);
}

#[test]
fn a_different_decision_is_named_with_file_line_frame_and_both_values() {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    write_lines(right.path(), JOURNAL, &journal(1, 2));

    let report = compare(&left, &right);

    assert_eq!(report.verdict.exit_code(), 1);
    assert_eq!(report.total_divergences, 1);
    assert_eq!(report.first_diverged_seq, Some(5));
    assert_eq!(
        report.divergences[0].to_string(),
        "scene.journal.jsonl, строка 2, video_step, кадр 5, поле slot: 1 против 2"
    );
}

/// Записи с номерами `numbers` в порядке строк файла; содержимое записи определяется её номером.
fn numbered_journal(numbers: &[u64]) -> Vec<Value> {
    let mut lines = vec![json!({"k": "header", "schema": 3})];
    lines.extend(
        numbers
            .iter()
            .map(|n| json!({"t": n * 10, "n": n, "k": "screen_tick", "tick": n, "shown_seq": n})),
    );
    lines.push(json!({"k": "footer", "ended_ns": 99}));
    lines
}

fn compare_journals(left_lines: &[Value], right_lines: &[Value]) -> CompareReport {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    write_lines(left.path(), JOURNAL, left_lines);
    write_lines(right.path(), JOURNAL, right_lines);
    compare(&left, &right)
}

#[test]
fn line_order_does_not_matter_while_the_numbers_are_the_same() {
    // Номера начинаются не с единицы: так начинается файл после вытесненной предыстории.
    let report = compare_journals(
        &numbered_journal(&[40, 41, 42, 43]),
        &numbered_journal(&[42, 40, 43, 41]),
    );

    assert_eq!(report.verdict, Verdict::Match, "{report:?}");
}

#[test]
fn swapped_numbers_are_a_divergence() {
    let mut swapped = numbered_journal(&[1, 2, 3]);
    swapped[1]["n"] = json!(2);
    swapped[2]["n"] = json!(1);

    let report = compare_journals(&numbered_journal(&[1, 2, 3]), &swapped);

    assert_eq!(report.verdict, Verdict::Diverged);
    assert_eq!(report.first_diverged_seq, Some(1));
    assert!(
        report.divergences.iter().any(|found| found.field == "tick"),
        "{report:?}"
    );
}

#[test]
fn a_hole_in_the_numbers_is_named_even_when_both_runs_have_it() {
    let holed = numbered_journal(&[1, 2, 5, 6]);

    let report = compare_journals(&holed, &holed);

    assert_eq!(report.verdict, Verdict::Diverged);
    assert_eq!(report.total_divergences, 2, "по дыре на прогон");
    assert_eq!(
        report.divergences[0].to_string(),
        "scene.journal.jsonl, строка 4, дыра в номерах, поле n: \"нет номеров 3..=4 в первом прогоне\" против нет"
    );
}

#[test]
fn a_hole_longer_than_the_window_does_not_hang_and_loses_nothing() {
    let mut numbers = vec![1];
    numbers.extend(3..40);

    let report = compare_journals(&numbered_journal(&numbers), &numbered_journal(&numbers));

    assert_eq!(report.total_divergences, 2);
    assert_eq!(report.files[0].left_lines, numbers.len() as u64 + 2);
}

#[test]
fn a_record_later_than_the_window_is_an_honest_error() {
    // Номер 2 стоит после девяти следующих, а окно — восемь строк.
    let late = numbered_journal(&[1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 2]);

    let report = compare_journals(&late, &late);

    assert_eq!(report.verdict, Verdict::Incomparable);
    let reason = report.reason.unwrap();
    assert!(reason.contains("номер 2") && reason.contains("окно"), "{reason}");
}

#[test]
fn a_repeated_number_or_a_record_without_one_is_refused() {
    let repeated = numbered_journal(&[1, 2, 2]);
    assert_eq!(compare_journals(&repeated, &repeated).verdict, Verdict::Incomparable);

    let mut unnumbered = numbered_journal(&[1, 2]);
    unnumbered[1].as_object_mut().unwrap().remove("n");
    let report = compare_journals(&unnumbered, &unnumbered);
    assert!(report.reason.unwrap().contains("нет номера"));
}

#[test]
fn a_missing_tail_is_a_divergence() {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    write_lines(right.path(), JOURNAL, &journal(1, 1)[..2]);

    let report = compare(&left, &right);

    assert_eq!(report.verdict, Verdict::Diverged);
    assert_eq!(report.total_divergences, 2);
    assert_eq!(report.divergences[0].line, 3);
    assert!(report.divergences[0].right.is_none(), "строки у второго прогона нет");
}

#[test]
fn one_different_frame_sum_is_found() {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    write_lines(
        right.path(),
        SCREEN_SUMS_FILE_NAME,
        &[json!({"tick": 1, "shown_seq": 5, "sum": 8, "width": 4, "height": 2, "format": "Bgra8"})],
    );

    let report = compare(&left, &right);

    assert_eq!(report.total_divergences, 1);
    let found = &report.divergences[0];
    assert_eq!(
        (found.file.as_str(), found.field.as_str()),
        (SCREEN_SUMS_FILE_NAME, "sum")
    );
    assert_eq!(report.first_diverged_seq, Some(5));
}

#[test]
fn signed_zero_is_a_different_bit_pattern() {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    let with_value = |value: f64| {
        let mut lines = journal(1, 1);
        lines[2]["gain"] = json!(value);
        lines
    };
    write_lines(left.path(), JOURNAL, &with_value(0.0));
    write_lines(right.path(), JOURNAL, &with_value(-0.0));

    assert_eq!(compare(&left, &right).verdict, Verdict::Diverged);
}

#[test]
fn a_broken_line_is_an_honest_error_even_when_both_runs_have_it() {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    for folder in [&left, &right] {
        std::fs::write(folder.path().join(VIDEO_SUMS_FILE_NAME), "{\"seq\":5,\n").unwrap();
    }

    let report = compare(&left, &right);

    assert_eq!(report.verdict.exit_code(), 2);
    let reason = report.reason.unwrap();
    assert!(reason.contains("video-sums.jsonl, строка 1: битая строка"), "{reason}");
}

#[test]
fn a_line_cut_in_the_middle_is_not_silently_accepted() {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    std::fs::write(right.path().join(JOURNAL), "{\"k\":\"header\"}").unwrap();

    let report = compare(&left, &right);

    assert_eq!(report.verdict, Verdict::Incomparable);
    assert!(report.reason.unwrap().contains("запись оборвана"));
}

#[test]
fn journals_cut_on_both_sides_are_not_called_equal() {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    for folder in [&left, &right] {
        write_lines(folder.path(), JOURNAL, &journal(1, 1)[..2]);
    }

    assert_eq!(compare(&left, &right).verdict, Verdict::Incomparable);
}

#[test]
fn different_fingerprints_or_a_missing_journal_cannot_be_compared() {
    let (left, right) = (run("cmp-a", 1), run("cmp-b", 1));
    let other = json!({"scene": "scene-b", "build": "abc", "settings": {"denoise": true}});
    std::fs::write(right.path().join(FINGERPRINT_FILE_NAME), other.to_string()).unwrap();
    let report = compare(&left, &right);
    assert_eq!(report.verdict, Verdict::Incomparable);
    assert_eq!(report.reason.unwrap(), "разные отпечатки прогонов: scene");

    let right = run("cmp-c", 1);
    std::fs::remove_file(right.path().join(JOURNAL)).unwrap();
    let report = compare(&left, &right);
    assert_eq!(report.verdict, Verdict::Incomparable);
    assert!(report.reason.unwrap().contains("нет журнала прогона"));
}
