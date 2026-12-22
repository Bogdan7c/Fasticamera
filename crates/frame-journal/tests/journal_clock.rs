#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Часы службы: все метки журнала берутся из порта [`JournalClock`], а не из часов устройства.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::{TempDir, begin, camera_frame, enable, end, fast_config, read_lines, service_in};
use frame_journal::{JournalClock, JournalConfig};
use serde_json::Value;

/// Часы, которые двигает тест: сами не идут.
struct ManualClock(AtomicU64);

impl ManualClock {
    fn at(start_ns: u64) -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(start_ns)))
    }

    fn set(&self, now_ns: u64) {
        self.0.store(now_ns, Ordering::SeqCst);
    }
}

impl JournalClock for ManualClock {
    fn boottime_ns(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Окно предыстории тестов, нс (см. [`fast_config`]: 500 мс).
const PREHISTORY_NS: u64 = 500_000_000;

fn camera_stamps(lines: &[Value]) -> Vec<(u64, u64)> {
    lines
        .iter()
        .filter(|line| line["k"] == "camera_frame")
        .map(|line| (line["seq"].as_u64().unwrap(), line["t"].as_u64().unwrap()))
        .collect()
}

#[test]
fn records_header_and_end_are_stamped_by_the_service_clock() {
    let temp = TempDir::new("clock-stamps");
    let clock = ManualClock::at(1_000);
    let service = service_in(temp.path(), fast_config());
    // Приёмник роздан до задания часов: он обязан увидеть те же часы.
    let sink = service.sink();
    let service = service.with_clock(Arc::clone(&clock) as Arc<dyn JournalClock>);
    enable(&service);

    sink.emit_base(|| camera_frame(1));
    clock.set(2_000);
    let path = begin(&service, "clock.mov");
    clock.set(3_000);
    sink.emit_base(|| camera_frame(2));
    clock.set(4_000);
    end(&service);

    let lines = read_lines(&path);
    assert_eq!(lines[0]["started_ns"], 2_000);
    assert_eq!(camera_stamps(&lines), vec![(1, 1_000), (2, 3_000)]);
    assert_eq!(lines.last().unwrap()["ended_ns"], 4_000);
}

#[test]
fn prehistory_does_not_age_while_the_service_clock_stands() {
    let temp = TempDir::new("clock-standing");
    let clock = ManualClock::at(10 * PREHISTORY_NS);
    let service = service_in(temp.path(), fast_config()).with_clock(Arc::clone(&clock) as Arc<dyn JournalClock>);
    enable(&service);
    service.sink().emit_base(|| camera_frame(1));
    // Настоящего времени проходит больше окна, а по часам службы — ноль.
    std::thread::sleep(Duration::from_millis(700));

    let path = begin(&service, "standing.mov");
    end(&service);

    assert_eq!(camera_stamps(&read_lines(&path)), vec![(1, 10 * PREHISTORY_NS)]);
}

#[test]
fn prehistory_ages_by_the_service_clock() {
    let temp = TempDir::new("clock-aging");
    let clock = ManualClock::at(PREHISTORY_NS);
    let service = service_in(temp.path(), fast_config()).with_clock(Arc::clone(&clock) as Arc<dyn JournalClock>);
    enable(&service);
    service.sink().emit_base(|| camera_frame(1));
    clock.set(3 * PREHISTORY_NS);
    service.sink().emit_base(|| camera_frame(2));

    let path = begin(&service, "aging.mov");
    end(&service);

    // Настоящего времени прошли миллисекунды: запись 1 выброшена только потому, что ушли часы службы.
    assert_eq!(camera_stamps(&read_lines(&path)), vec![(2, 3 * PREHISTORY_NS)]);
}

#[test]
fn writer_own_loss_event_is_stamped_by_the_service_clock() {
    let temp = TempDir::new("clock-loss");
    let clock = ManualClock::at(7_000);
    let config = JournalConfig {
        prehistory_max_records: 1,
        ..fast_config()
    };
    let service = service_in(temp.path(), config).with_clock(Arc::clone(&clock) as Arc<dyn JournalClock>);
    enable(&service);
    let sink = service.sink();
    sink.emit_base(|| camera_frame(1));
    sink.emit_base(|| camera_frame(2));

    // Вытеснение из предыстории пишет поток записи сам, уже во время открытия файла.
    let path = begin(&service, "loss.mov");
    end(&service);

    let lines = read_lines(&path);
    let lost: Vec<u64> = lines
        .iter()
        .filter(|line| line["event"] == "journal_records_lost")
        .map(|line| line["t"].as_u64().unwrap())
        .collect();
    assert_eq!(lost, vec![7_000]);
}
