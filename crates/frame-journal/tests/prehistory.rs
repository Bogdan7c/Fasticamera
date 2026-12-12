#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Предыстория (E6): свежие записи до `begin_recording` попадают в файл сразу после заголовка.

mod common;

use std::time::Duration;

use common::{TempDir, begin, camera_frame, enable, end, read_lines, service_in};
use frame_journal::JournalConfig;

#[test]
fn only_records_younger_than_the_window_precede_the_recording() {
    let temp = TempDir::new("prehistory");
    let config = JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        prehistory_ms: 300,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable(&service);
    let sink = service.sink();

    sink.emit_base(|| camera_frame(1)); // к моменту begin станет старше окна
    std::thread::sleep(Duration::from_millis(450));
    sink.emit_base(|| camera_frame(2));
    sink.emit_base(|| camera_frame(3));
    let path = begin(&service, "pre.mov");
    sink.emit_base(|| camera_frame(4));
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["k"], "header");
    assert_eq!(lines[0]["prehistory_records"], 2);
    let seqs: Vec<u64> = lines
        .iter()
        .filter(|line| line["k"] == "camera_frame")
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(
        seqs,
        vec![2, 3, 4],
        "запись 1 старше предыстории и в файл не попала; порядок сохранён"
    );
    assert_eq!(lines[1]["seq"], 2, "предыстория идёт сразу после заголовка");
    assert_eq!(lines[2]["seq"], 3);
}

#[test]
fn prehistory_limit_by_count_is_counted_as_lost_and_visible() {
    let temp = TempDir::new("prehistory-limit");
    let config = JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        prehistory_ms: 10_000,
        prehistory_max_records: 3,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable(&service);
    let sink = service.sink();
    for seq in 1..=10 {
        sink.emit_base(|| camera_frame(seq));
    }
    std::thread::sleep(Duration::from_millis(100)); // поток записи успел вычерпать очередь в предысторию
    let path = begin(&service, "limit.mov");
    let summary = end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["prehistory_records"], 3);
    let seqs: Vec<u64> = lines
        .iter()
        .filter(|line| line["k"] == "camera_frame")
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, vec![8, 9, 10], "остались самые свежие");
    let lost: u64 = lines
        .iter()
        .filter(|line| line["event"] == "journal_records_lost")
        .map(|line| line["count"].as_u64().unwrap())
        .sum();
    assert_eq!(lost, 7);
    assert_eq!(summary.records_lost, 7);
}
