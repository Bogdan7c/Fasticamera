//! Тесты журнала прогона: что реально лежит в файле, что считают счётчики, что происходит при отказе записи.

use std::io::Write;

use super::*;
use crate::test_support::{ManualClock, TempDir, read_json_lines};

/// Приёмник, который всегда отказывает: имитация переполненного диска.
struct FailingSink;

impl Write for FailingSink {
    fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("диск полон"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn all_services_have_distinct_indexes_and_names() {
    let mut names: Vec<_> = StubService::ALL.iter().map(|service| service.name()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), StubService::ALL.len(), "имена служб уникальны");
    for (expected, service) in StubService::ALL.iter().enumerate() {
        assert_eq!(service.index(), expected, "номер службы {}", service.name());
    }
}

#[test]
fn record_writes_one_json_line_with_all_fields() {
    let dir = TempDir::new("journal-line");
    let clock = ManualClock::starting_at(42_000);
    let journal = RunJournal::open(dir.path(), clock.clone()).expect("журнал открывается");

    journal.record(StubService::Haptics, "play", "selection_tick", StubOutcome::Unsupported);
    clock.advance(1_000);
    journal.record(
        StubService::Gallery,
        "open_system_gallery",
        "",
        StubOutcome::Unsupported,
    );

    let lines = read_json_lines(&dir.path().join(JOURNAL_FILE_NAME));
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0],
        serde_json::json!({
            "seq": 1, "t_ns": 42_000, "service": "haptics", "call": "play",
            "detail": "selection_tick", "outcome": "unsupported"
        })
    );
    assert_eq!(lines[1]["seq"], 2);
    assert_eq!(lines[1]["t_ns"], 43_000);
    assert_eq!(lines[1]["service"], "gallery");
}

#[test]
fn detail_with_quotes_and_newlines_stays_one_valid_line() {
    let dir = TempDir::new("journal-escape");
    let journal = RunJournal::open(dir.path(), ManualClock::starting_at(0)).expect("журнал открывается");
    let tricky = "имя \"с кавычками\"\nи переводом строки\\";

    journal.record(StubService::OperatorPrompt, "show", tricky, StubOutcome::Accepted);

    let text = std::fs::read_to_string(dir.path().join(JOURNAL_FILE_NAME)).expect("читается");
    assert_eq!(text.lines().count(), 1, "перевод строки внутри detail не рвёт запись");
    let lines = read_json_lines(&dir.path().join(JOURNAL_FILE_NAME));
    assert_eq!(lines[0]["detail"], tricky);
}

#[test]
fn counters_are_per_service_and_shared_between_clones() {
    let dir = TempDir::new("journal-counters");
    let journal = RunJournal::open(dir.path(), ManualClock::starting_at(0)).expect("журнал открывается");
    let clone = journal.clone();

    journal.record(StubService::Haptics, "play", "a", StubOutcome::Unsupported);
    clone.record(StubService::Haptics, "play", "b", StubOutcome::Unsupported);
    clone.record(StubService::Thermal, "current_status", "", StubOutcome::Unsupported);

    assert_eq!(journal.count(StubService::Haptics), 2);
    assert_eq!(journal.count(StubService::Thermal), 1);
    assert_eq!(journal.count(StubService::Power), 0, "чужая служба не тронута");
    let snapshot = clone.snapshot();
    assert_eq!(snapshot.total(), 3);
    assert_eq!(
        snapshot.touched_services(),
        vec![(StubService::Haptics, 2), (StubService::Thermal, 1)]
    );
    let lines = read_json_lines(&dir.path().join(JOURNAL_FILE_NAME));
    assert_eq!(lines.len(), 3, "клоны пишут в один файл");
}

#[test]
fn opening_existing_journal_appends_instead_of_truncating() {
    let dir = TempDir::new("journal-append");
    let first = RunJournal::open(dir.path(), ManualClock::starting_at(0)).expect("журнал открывается");
    first.record(StubService::Haptics, "play", "", StubOutcome::Unsupported);
    drop(first);

    let second = RunJournal::open(dir.path(), ManualClock::starting_at(0)).expect("журнал открывается");
    second.record(StubService::Haptics, "play", "", StubOutcome::Unsupported);

    assert_eq!(read_json_lines(&dir.path().join(JOURNAL_FILE_NAME)).len(), 2);
}

#[test]
fn missing_run_directory_is_a_typed_error_with_the_path() {
    let dir = TempDir::new("journal-missing");
    let missing = dir.path().join("нет-такой-папки");

    let error = RunJournal::open(&missing, ManualClock::starting_at(0)).expect_err("папки нет");

    let JournalError::Open { path, .. } = &error;
    assert_eq!(path, &missing.join(JOURNAL_FILE_NAME));
    assert!(error.to_string().contains("нет-такой-папки"));
}

#[test]
fn write_failure_is_counted_but_service_counters_keep_working() {
    let journal = RunJournal::from_writer(Box::new(FailingSink), ManualClock::starting_at(0));

    journal.record(StubService::Haptics, "play", "", StubOutcome::Unsupported);
    journal.record(StubService::Haptics, "play", "", StubOutcome::Unsupported);

    assert_eq!(journal.write_failures(), 2, "отказ записи не глотается");
    assert_eq!(
        journal.count(StubService::Haptics),
        2,
        "в памяти обращения всё равно видны"
    );
    assert_eq!(journal.snapshot().write_failures(), 2);
}

#[test]
fn concurrent_records_keep_file_order_equal_to_sequence_order() {
    let dir = TempDir::new("journal-threads");
    let journal = RunJournal::open(dir.path(), ManualClock::starting_at(0)).expect("журнал открывается");
    let handles: Vec<_> = (0..4)
        .map(|worker| {
            let journal = journal.clone();
            std::thread::spawn(move || {
                for call in 0..50 {
                    journal.record(
                        StubService::Motion,
                        "start_gyro",
                        &format!("{worker}/{call}"),
                        StubOutcome::Unsupported,
                    );
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("поток записи не падает");
    }

    let lines = read_json_lines(&dir.path().join(JOURNAL_FILE_NAME));
    assert_eq!(lines.len(), 200);
    let sequence: Vec<u64> = lines
        .iter()
        .map(|line| line["seq"].as_u64().expect("seq — число"))
        .collect();
    assert_eq!(
        sequence,
        (1..=200).collect::<Vec<_>>(),
        "строки идут в порядке номеров без пропусков"
    );
    assert_eq!(journal.count(StubService::Motion), 200);
}
