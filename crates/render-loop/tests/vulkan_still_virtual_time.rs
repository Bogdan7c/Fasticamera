//! Часы порта доходят до движка снимков (`attach_time`): срок ожидания доказательства показа идёт по ним.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod continuity_rig;
mod still_rig;
mod support;
mod vulkan_support;

use std::sync::Arc;
use std::time::Duration;

use render_loop::backend::DisplayBackend;
use render_loop::config::StillDevelopConfig;
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use still_rig::{JPEG, StillBench, offer_readback, plan, setup, shown_at};
use support::{Journal, SIZE, fake_surface};

/// Срок ожидания записей показа: настоящий сон теста заведомо дольше него.
const PRESENTATION_WAIT: Duration = Duration::from_millis(50);

fn wait_expired(bench: &StillBench) -> u64 {
    bench
        .rig
        .backend
        .still_diagnostics()
        .expect("снимки")
        .presentation
        .wait_expired
}

/// Записей показа на ПК нет, поэтому снимок ждёт срок и берёт кадр по оценке. Пока часы порта стоят, срок не
/// выходит, сколько бы настоящего времени ни прошло.
#[test]
fn attached_port_time_reaches_the_still_engine() {
    let config = StillDevelopConfig {
        presentation_wait_ms: u32::try_from(PRESENTATION_WAIT.as_millis()).expect("мало"),
        ..StillDevelopConfig::default()
    };
    let Some(mut bench) = setup(config, 12) else {
        return;
    };
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(0));
    // Часы выдаются без surface, как в потоке рендера.
    assert!(bench.rig.backend.detach().is_some(), "окно возвращено");
    bench.rig.backend.attach_time(time.clone());
    bench
        .rig
        .backend
        .attach(fake_surface(&Arc::new(Journal::default()), 2), SIZE)
        .expect("surface присоединяется заново");
    bench.frames(8);

    let sink = bench.begin(plan(1, shown_at(3), JPEG));
    std::thread::sleep(PRESENTATION_WAIT * 3);
    bench.frames(4);
    assert_eq!(wait_expired(&bench), 0, "часы порта стоят: срок не вышел");
    assert!(!sink.has_secured());

    time.advance(PRESENTATION_WAIT);
    assert!(bench.frames_until(20, || sink.has_secured()), "кадр снят по оценке");
    assert_eq!(wait_expired(&bench), 1);
    offer_readback(&mut bench, 1);
    assert!(bench.frames_until(60, || sink.finals() == 1));
    bench.rig.stream.producer().end_stream(bench.epoch);
    assert!(bench.rig.backend.detach().is_some());
}
