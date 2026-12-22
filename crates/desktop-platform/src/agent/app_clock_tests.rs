//! Отсчёт по часам приложения на ручных часах: не раньше срока, ровно в срок, и без зависания на стоящих.

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use shell_contract::time_source::TimeSource;

use super::{ClockStands, ensure_running, wait_until};
use crate::test_support::manual_time;

/// Настоящее время, за которое ждущий успел бы сто раз перепроверить часы (меньше предела стоящих часов).
const WATCH: Duration = Duration::from_millis(150);
/// Потолок настоящего ожидания исхода.
const OUTCOME_LIMIT: Duration = Duration::from_secs(5);

#[test]
fn a_hold_ends_exactly_when_the_application_clock_reaches_it() {
    let time = manual_time(1_000);
    let hold = Duration::from_millis(60);
    let deadline = time.instant() + hold;
    let (done, finished) = mpsc::channel();
    let waiting = Arc::clone(&time);
    let waiter = thread::spawn(move || done.send(wait_until(waiting.as_ref(), deadline)));

    time.advance(hold - Duration::from_nanos(1));
    assert!(
        finished.recv_timeout(WATCH).is_err(),
        "за 1 нс до срока удержание кончилось"
    );
    time.advance(Duration::from_nanos(1));

    assert_eq!(finished.recv_timeout(OUTCOME_LIMIT), Ok(Ok(())));
    waiter.join().expect("ждущий").expect("исход отправлен");
}

#[test]
fn a_standing_clock_refuses_instead_of_hanging() {
    let time = manual_time(1_000);
    let started = Instant::now();

    assert_eq!(
        wait_until(time.as_ref(), time.instant() + Duration::from_millis(60)),
        Err(ClockStands)
    );
    assert_eq!(ensure_running(time.as_ref()), Err(ClockStands));
    assert!(started.elapsed() < OUTCOME_LIMIT, "отказ не должен тянуться");
}
