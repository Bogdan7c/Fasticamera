#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
//! Сроки захвата и проявления идут по часам службы: ни раньше срока, ни от настоящего времени.

mod service_support;

use std::sync::Arc;
use std::time::Duration;

use photo_output::service::StillServiceConfig;
use service_support::{Rig, fast_config};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use still_contract::phase::StillPhase;
use still_contract::plan::{PrimaryFormat, RawOutput, StillId};

const NANOSECOND: Duration = Duration::from_nanos(1);

fn manual_time() -> Arc<ManualTimeSource> {
    ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(2))
}

/// Даёт рабочему потоку заведомо много настоящего времени и проверяет, что итога у снимка всё ещё нет.
fn assert_still_pending(rig: &Rig, id: u64) {
    std::thread::sleep(Duration::from_millis(60));
    let stats = rig.service.stats();
    assert_eq!(stats.timed_out, 0, "снимок {id} сорван раньше срока: {stats:?}");
}

fn assert_failed_by_deadline(rig: &Rig, id: u64, expected_reason: &str) {
    let phase = rig.wait_final(id);
    let text = format!("{phase:?}");
    assert!(
        matches!(phase, StillPhase::Failed { id: failed, .. } if failed == StillId(id)),
        "{text}"
    );
    assert!(text.contains(expected_reason), "{text}");
    assert_eq!(rig.service.stats().timed_out, 1);
}

#[test]
fn capture_deadline_follows_the_service_clock_to_the_nanosecond() {
    // Срок короче ожидания теста в настоящем времени: на настоящих часах он сработал бы сам.
    let config = StillServiceConfig {
        capture_timeout_ms: 20,
        ..fast_config()
    };
    let time = manual_time();
    let rig = Rig::start_with_time(config, time.clone());
    rig.admit(1);

    assert_still_pending(&rig, 1); // время стоит
    time.advance(Duration::from_millis(20) - NANOSECOND);
    assert_still_pending(&rig, 1);
    time.advance(NANOSECOND);

    assert_failed_by_deadline(&rig, 1, "кадр не захвачен");
}

#[test]
fn develop_deadline_counts_from_arrival_on_the_service_clock() {
    let config = StillServiceConfig {
        develop_timeout_ms: 20,
        ..fast_config()
    };
    let time = manual_time();
    let rig = Rig::start_with_time(config, time.clone());
    rig.admit(1);
    time.advance(Duration::from_millis(5));
    rig.secure(1, PrimaryFormat::Jpeg, RawOutput::Skip);

    assert_still_pending(&rig, 1);
    time.advance(Duration::from_millis(20) - NANOSECOND);
    assert_still_pending(&rig, 1);
    time.advance(NANOSECOND);

    assert_failed_by_deadline(&rig, 1, "проявление не закончено");
}
