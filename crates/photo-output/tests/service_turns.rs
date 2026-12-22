#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
// Очереди ходов на телефоне нет: тест только для ПК.
#![cfg(not(target_os = "android"))]
//! Служба снимков за очередью ходов (`sim-10`): ответ приходит за один `settle`, срок идёт по часам водителя, а
//! порядок фаз не зависит от настоящих задержек.

mod service_support;

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use service_support::{Rig, facts_for, fast_config, raw_for, readback_for};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};
use still_contract::develop::DevelopEvent;
use still_contract::plan::{PrimaryFormat, RawOutput, StillId};

const REPEATS: u64 = 20;

/// Один прогон: снимок 1 доходит до файлов, снимок 2 без кадра срывается по сроку.
fn run_scenario(seed: u64) -> Vec<String> {
    let config = fast_config();
    let capture_timeout = Duration::from_millis(config.capture_timeout_ms);
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(2));
    let table = TurnTable::new(
        time.clone(),
        TurnLimits {
            longest_turn: Duration::from_secs(20),
            most_rounds: 1000,
        },
    );
    let _dismiss = DismissOnDrop(Arc::clone(&table));

    // Службу создаёт участник очереди — так её поток получает место за столом.
    let (ready, started) = mpsc::channel();
    let service_time = time.clone();
    let root = table
        .spawn("root", move || {
            ready
                .send(Rig::start_with_time(config, service_time))
                .expect("тест ждёт");
        })
        .expect("корень");
    table.settle().expect("старт");
    root.join().expect("корень");
    let rig = started.try_recv().expect("служба запущена");

    let mut jitter = seed;
    let mut seen = Vec::new();
    let mut step = || {
        jitter = jitter.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        thread::sleep(Duration::from_micros((jitter >> 40) % 2_000));
        table.settle().expect("тишина");
        seen.push(format!(
            "phases={:?} offers={}",
            rig.phases.all(),
            rig.targets.offer_order().len()
        ));
    };

    rig.admit(1);
    rig.send(DevelopEvent::Secured {
        facts: facts_for(1, PrimaryFormat::Jpeg, RawOutput::Dng),
        raw: Some(raw_for()),
    });
    step();
    rig.send(DevelopEvent::PrimaryReadback {
        id: StillId(1),
        image: readback_for(7),
    });
    step();
    rig.admit(2);
    step();
    // Настоящее время идёт, часы водителя стоят: снимок 2 ждёт.
    thread::sleep(Duration::from_millis(5));
    time.advance(capture_timeout - Duration::from_nanos(1));
    step();
    time.advance(Duration::from_nanos(1));
    step();

    table.dismiss();
    seen
}

#[test]
fn a_reply_arrives_within_one_settle_and_repeats_exactly() {
    let first = run_scenario(1);
    assert!(
        first[0].contains("Secured") && first[0].contains("offers=1"),
        "цель выдана в том же шаге: {first:#?}"
    );
    assert!(first[1].contains("Saved"), "файл записан в том же шаге: {first:#?}");
    assert!(!first[3].contains("Failed"), "до срока снимок жив: {first:#?}");
    assert!(first[4].contains("Failed"), "срок вышел по часам водителя: {first:#?}");
    for seed in 2..=REPEATS {
        assert_eq!(run_scenario(seed), first, "прогон {seed}");
    }
}
