//! Ожидания этого ящика за очередью ходов (`sim-10`): предел идёт по часам водителя, а не по настоящим.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::clock::{BoottimeNanos, MonotonicNanos};
use crate::event_queue::{ShellQueueConfig, shell_event_channel};
use crate::surface::{SurfaceGeneration, SurfaceReleaseOutcome, surface_release_handoff};
use crate::time_source::fake::ManualTimeSource;
use crate::turns::Wait;
use crate::turns::table::{DismissOnDrop, TurnLimits, TurnTable};
use crate::vsync::{VsyncOrKick, VsyncSlot, VsyncWait};

const LIMIT: Duration = Duration::from_millis(10);

fn table() -> (Arc<TurnTable>, Arc<ManualTimeSource>, DismissOnDrop) {
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
    let table = TurnTable::new(
        time.clone(),
        TurnLimits {
            longest_turn: Duration::from_secs(20),
            most_rounds: 100,
        },
    );
    let guard = DismissOnDrop(Arc::clone(&table));
    (table, time, guard)
}

/// `wait` с пределом [`LIMIT`] обязано кончиться ровно тогда, когда до предела дошли часы водителя.
fn assert_ends_by_the_drivers_clock<Outcome>(wait: impl FnOnce() -> Outcome + Send + 'static, expected: Outcome)
where
    Outcome: PartialEq + std::fmt::Debug + Send + 'static,
{
    let (table, time, _guard) = table();
    let (done, outcome) = mpsc::channel();
    table
        .spawn("waiter", move || done.send(wait()).expect("тест ждёт"))
        .expect("поток");
    table.settle().expect("старт");
    thread::sleep(LIMIT * 3);
    table.settle().expect("часы стоят");
    assert!(outcome.try_recv().is_err(), "настоящее время предел не двигает");
    time.advance(LIMIT - Duration::from_nanos(1));
    table.settle().expect("рано");
    assert!(outcome.try_recv().is_err(), "за 1 нс до предела");
    time.advance(Duration::from_nanos(1));
    table.settle().expect("пора");
    assert_eq!(outcome.try_recv().expect("ожидание кончилось"), expected);
}

#[test]
fn vsync_waits_end_by_the_drivers_clock() {
    assert_ends_by_the_drivers_clock(
        || VsyncSlot::new().wait_next(VsyncSlot::NOTHING_SEEN, LIMIT),
        VsyncWait::TimedOut,
    );
    assert_ends_by_the_drivers_clock(
        || VsyncSlot::new().wait_next_or_kick(VsyncSlot::NOTHING_SEEN, LIMIT),
        VsyncOrKick::TimedOut,
    );
}

#[test]
fn a_kick_between_steps_is_seen_within_one_settle() {
    let (table, _time, _guard) = table();
    let slot = Arc::new(VsyncSlot::new());
    let (done, outcome) = mpsc::channel();
    let waiting = Arc::clone(&slot);
    table
        .spawn("render", move || {
            done.send(waiting.wait_next_or_kick(VsyncSlot::NOTHING_SEEN, LIMIT))
                .expect("тест ждёт");
        })
        .expect("поток");
    table.settle().expect("старт");
    slot.kick();
    table.settle().expect("шаг");
    assert_eq!(outcome.try_recv(), Ok(VsyncOrKick::Kicked));
}

#[test]
fn a_zero_timeout_probe_is_not_work() {
    let (table, _time, _guard) = table();
    let slot = Arc::new(VsyncSlot::new());
    let probed = Arc::clone(&slot);
    let (sender, receiver) = shell_event_channel(ShellQueueConfig::default()).expect("очередь");
    table
        .spawn("poller", move || {
            // Одно ожидание на весь опрос: проверка с нулевым пределом внутри не должна выглядеть делом.
            let wait = Wait::begin();
            while !probed.is_stopped() {
                let _ = probed.wait_next(VsyncSlot::NOTHING_SEEN, Duration::ZERO);
                let _ = receiver.recv_timeout(Duration::ZERO);
                wait.pause(Duration::from_millis(1));
            }
        })
        .expect("поток");
    table.settle().expect("поток успокоился");
    slot.stop();
    table.settle().expect("вышел");
    drop(sender);
}

#[test]
fn the_shell_event_queue_waits_by_the_drivers_clock() {
    let (sender, receiver) = shell_event_channel(ShellQueueConfig::default()).expect("очередь");
    assert_ends_by_the_drivers_clock(
        move || {
            let outcome = receiver.recv_timeout(LIMIT).err();
            drop(sender);
            outcome
        },
        Some(crate::event_queue::ReceiveError::Timeout),
    );
}

#[test]
fn a_surface_receipt_waits_by_the_drivers_clock() {
    let (request, waiter) = surface_release_handoff(SurfaceGeneration::new(1));
    assert_ends_by_the_drivers_clock(
        move || {
            let outcome = waiter.wait(LIMIT);
            drop(request);
            outcome
        },
        SurfaceReleaseOutcome::TimedOut,
    );
}
