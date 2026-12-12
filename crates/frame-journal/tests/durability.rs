#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Живучесть: сброс по времени, оборванный журнал, паника.

mod common;

use std::time::Duration;

use common::{TempDir, begin, camera_frame, enable, end, fast_config, read_lines, service_in, wait_until};
use frame_journal::JournalConfig;

fn file_has_kind(path: &std::path::Path, kind: &str) -> bool {
    std::fs::read_to_string(path)
        .map(|text| text.lines().any(|line| line.contains(&format!("\"k\":\"{kind}\""))))
        .unwrap_or(false)
}

#[test]
fn record_reaches_the_disk_within_flush_plus_drain_interval_without_closing() {
    let temp = TempDir::new("flush");
    let config = JournalConfig {
        drain_interval_ms: 10,
        flush_interval_ms: 50,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "flush.mov");

    sink.emit_base(|| camera_frame(1));
    // flush 50 + drain 10 + запас на планировщик.
    let waited = wait_until(Duration::from_millis(50 + 10 + 500), || {
        file_has_kind(&path, "camera_frame")
    });

    assert!(waited.is_some(), "запись не появилась на диске, пока журнал открыт");
    end(&service);
}

#[test]
fn dropped_service_leaves_a_readable_journal_without_footer() {
    let temp = TempDir::new("torn");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "torn.mov");
    for seq in 0..5 {
        sink.emit_base(|| camera_frame(seq));
    }

    drop(service); // «процесс умер» без end_recording

    let lines = read_lines(&path);
    assert_eq!(lines[0]["k"], "header");
    assert_eq!(
        lines.iter().filter(|line| line["k"] == "camera_frame").count(),
        5,
        "записи до остановки сброшены на диск"
    );
    assert!(
        lines.iter().all(|line| line["k"] != "footer"),
        "итога нет: журнал оборван"
    );
    assert!(!sink.is_base_active(), "после гибели службы приёмник выключен");
}

#[test]
fn torn_last_line_is_detectable_while_earlier_lines_stay_readable() {
    let temp = TempDir::new("torn-tail");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "tail.mov");
    sink.emit_base(|| camera_frame(1));
    drop(service);
    // Мгновенная гибель процесса может оставить обрезанную последнюю строку.
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("{\"t\":1,\"k\":\"camera_fr");
    std::fs::write(&path, &text).unwrap();

    let complete: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert_eq!(
        complete.len(),
        2,
        "заголовок и запись читаются, обрезанная строка пропущена"
    );
    assert!(complete.iter().all(|line| line["k"] != "footer"));
}

#[test]
fn panic_event_is_written_and_flushed_in_the_next_tick_not_after_the_flush_interval() {
    let temp = TempDir::new("panic");
    // Период сброса огромный: если паника ждёт его, тест это увидит.
    let config = JournalConfig {
        drain_interval_ms: 10,
        flush_interval_ms: 10_000,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable(&service);
    let path = begin(&service, "panic.mov");

    service.note_panic("render-loop", "index out of bounds");

    let waited = wait_until(Duration::from_millis(1000), || file_has_kind(&path, "event"));
    assert!(waited.is_some(), "событие паники не попало на диск в ближайший такт");
    let summary = end(&service);

    let lines = read_lines(&path);
    let panic = lines
        .iter()
        .find(|line| line["event"] == "panic")
        .expect("событие panic в файле");
    assert_eq!(panic["k"], "event");
    assert_eq!(panic["thread"], "render-loop");
    assert_eq!(panic["message"], "index out of bounds");
    assert!(panic["t"].as_u64().is_some());
    assert_eq!(lines.last().unwrap()["events"]["panic"], 1);
    assert_eq!(summary.records_written, 1);
}

#[test]
fn panic_with_journal_off_is_ignored() {
    let temp = TempDir::new("panic-off");
    let service = service_in(&temp.path().join("fr"), fast_config());
    service.note_panic("t", "m");
    assert!(!temp.path().join("fr").exists(), "выключенный журнал файлов не создаёт");
}
