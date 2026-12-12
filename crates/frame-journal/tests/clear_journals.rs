#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Очистка журналов (FR19): закрытые удаляются, открытый не трогается, исход называет числа.

mod common;

use common::{TempDir, begin, camera_frame, enable, end, fast_config, service_in};
use frame_journal::{ClearOutcome, ClearSummary};

#[test]
fn clear_removes_closed_journals_and_keeps_the_open_one() {
    let temp = TempDir::new("clear");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let sink = service.sink();

    let closed_a = begin(&service, "a.mov");
    sink.emit_base(|| camera_frame(1));
    let summary_a = end(&service);
    let closed_b = begin(&service, "b.mov");
    end(&service);
    let open = begin(&service, "c.mov");
    sink.emit_base(|| camera_frame(2));

    let outcome = service.clear_journals();

    let ClearOutcome::Cleared(summary) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(summary.removed_files, 2);
    assert!(summary.removed_bytes > 0);
    assert_eq!(summary.failed_files, 0);
    assert!(summary.kept_open_journal);
    assert!(!closed_a.exists() && !closed_b.exists());
    assert!(open.exists(), "открытый журнал очистка не трогает");
    assert_eq!(summary_a.records_written, 1);

    // Открытый журнал продолжает писаться и закрывается штатно; следующая очистка забирает и его.
    end(&service);
    assert!(std::fs::read_to_string(&open).unwrap().contains("\"k\":\"footer\""));
    let open_size = std::fs::metadata(&open).unwrap().len();
    assert_eq!(
        service.clear_journals(),
        ClearOutcome::Cleared(ClearSummary {
            removed_files: 1,
            removed_bytes: open_size,
            failed_files: 0,
            kept_open_journal: false
        })
    );
}

#[test]
fn clear_works_while_the_journal_is_off() {
    let temp = TempDir::new("clear-off");
    std::fs::write(temp.path().join("old.journal.jsonl"), b"12345678").unwrap();
    std::fs::write(temp.path().join("readme.txt"), b"mine").unwrap();
    let service = service_in(temp.path(), fast_config());

    let outcome = service.clear_journals();

    assert_eq!(
        outcome,
        ClearOutcome::Cleared(ClearSummary {
            removed_files: 1,
            removed_bytes: 8,
            failed_files: 0,
            kept_open_journal: false
        })
    );
    assert!(temp.path().join("readme.txt").exists(), "чужие файлы не трогаем");
}
