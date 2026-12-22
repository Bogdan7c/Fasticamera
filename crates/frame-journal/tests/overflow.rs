#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Переполнение очереди: продюсер не ждёт, потери посчитаны и видны в файле (инварианты 1 и 3).

mod common;

use std::time::{Duration, Instant};

use common::{TempDir, begin, camera_frame, enable, end, read_lines, service_in};
use frame_journal::JournalConfig;

#[test]
fn overflow_never_blocks_the_producer_and_every_record_is_either_written_or_counted_lost() {
    let temp = TempDir::new("overflow");
    // Очередь на 8 записей, поток записи просыпается раз в секунду: пока тест отдаёт записи (миллисекунды),
    // очередь вычерпана не будет.
    let config = JournalConfig {
        queue_capacity: 8,
        drain_interval_ms: 1000,
        flush_interval_ms: 1000,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config);
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "overflow.mov");

    const EMITTED: u64 = 500;
    let mut slowest = Duration::ZERO;
    for seq in 0..EMITTED {
        let before = Instant::now();
        sink.emit_base(|| camera_frame(seq));
        slowest = slowest.max(before.elapsed());
    }
    assert!(
        slowest < Duration::from_millis(50),
        "emit ждал: самый долгий вызов {slowest:?}"
    );
    let summary = end(&service);

    let lines = read_lines(&path);
    let written = lines.iter().filter(|line| line["k"] == "camera_frame").count() as u64;
    let loss_events: Vec<_> = lines
        .iter()
        .filter(|line| line["event"] == "journal_records_lost")
        .collect();
    let lost: u64 = loss_events.iter().map(|line| line["count"].as_u64().unwrap()).sum();

    assert!(lost > 0, "очередь на 8 записей обязана переполниться");
    assert_eq!(written + lost, EMITTED, "записано + потеряно = отдано");
    assert_eq!(lines.last().unwrap()["records_lost"], lost, "итог называет то же число");
    assert_eq!(summary.records_lost, lost);
    assert_eq!(
        summary.records_written,
        written + loss_events.len() as u64,
        "записанные строки: записи и событие потери"
    );
    assert_eq!(
        lines.last().unwrap()["events"]["journal_records_lost"],
        loss_events.len() as u64
    );
}

#[test]
fn a_stepped_run_journal_loses_nothing_on_a_tiny_queue() {
    let temp = TempDir::new("overflow-wait");
    // Та же тесная очередь: без ожидания места почти все записи пропали бы.
    let config = JournalConfig {
        queue_capacity: 8,
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        ..JournalConfig::default()
    };
    let service = service_in(temp.path(), config).with_producers_waiting_for_room();
    enable(&service);
    let sink = service.sink();
    let path = begin(&service, "stepped.mov");

    const EMITTED: u64 = 200;
    for seq in 0..EMITTED {
        sink.emit_base(|| camera_frame(seq));
    }
    let summary = end(&service);

    let lines = read_lines(&path);
    let written = lines.iter().filter(|line| line["k"] == "camera_frame").count() as u64;
    assert_eq!(written, EMITTED, "каждая запись в файле");
    assert_eq!(summary.records_lost, 0);
}
