#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Приёмник, розданный до включения, живёт и после выключения и повторного включения журнала.

mod common;

use common::{TempDir, begin, camera_frame, enable, end, fast_config, read_lines, service_in};
use frame_journal::JournalDesired;

#[test]
fn sink_handed_out_before_enabling_works_across_off_on_cycles() {
    let temp = TempDir::new("lifecycle");
    let service = service_in(temp.path(), fast_config());
    let sink = service.sink(); // раздан, пока журнал выключен
    assert!(!sink.is_base_active());

    enable(&service);
    assert!(sink.is_base_active());
    let first = begin(&service, "one.mov");
    sink.emit_base(|| camera_frame(1));
    end(&service);

    service.set_desired(JournalDesired::disabled());
    assert!(!sink.is_base_active());
    enable(&service);
    assert!(sink.is_base_active());
    let second = begin(&service, "two.mov");
    sink.emit_base(|| camera_frame(2));
    end(&service);

    for (path, seq) in [(first, 1), (second, 2)] {
        let lines = read_lines(&path);
        let seqs: Vec<u64> = lines
            .iter()
            .filter(|line| line["k"] == "camera_frame")
            .map(|line| line["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![seq]);
        assert_eq!(lines.last().unwrap()["k"], "footer");
    }
}

#[test]
fn clones_of_the_sink_share_the_same_journal() {
    let temp = TempDir::new("clones");
    let service = service_in(temp.path(), fast_config());
    enable(&service);
    let sink_a = service.sink();
    let sink_b = sink_a.clone();
    let path = begin(&service, "clone.mov");
    sink_a.emit_base(|| camera_frame(1));
    sink_b.emit_base(|| camera_frame(2));
    end(&service);
    let seqs: Vec<u64> = read_lines(&path)
        .iter()
        .filter(|line| line["k"] == "camera_frame")
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, vec![1, 2]);
}
