//! Ожидание кадра за очередью ходов (`sim-10`): кадр доходит за один `settle`, предел идёт по часам водителя.

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};

use super::support::{Rig, latest_wins_config, queue_only};
use crate::stream::LosslessPoll;

#[test]
fn a_frame_wait_follows_the_drivers_clock_and_wakes_within_one_settle() {
    const LIMIT: Duration = Duration::from_millis(10);
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
    let table = TurnTable::new(
        time.clone(),
        TurnLimits {
            longest_turn: Duration::from_secs(20),
            most_rounds: 100,
        },
    );
    let _dismiss = DismissOnDrop(Arc::clone(&table));
    let mut rig = Rig::new(latest_wins_config());
    let consumer = rig.stream.attach_lossless_consumer(queue_only(2));
    rig.restart();
    consumer.start_receiving();

    let (report, polls) = mpsc::channel();
    table
        .spawn("consumer", move || {
            for _ in 0..2 {
                let poll = consumer.wait_next(LIMIT);
                let text = match poll {
                    LosslessPoll::Frame(lease) => format!("кадр {}", lease.passport().sensor_timestamp.as_nanos()),
                    other => format!("{other:?}"),
                };
                report.send(text).expect("тест ждёт");
            }
        })
        .expect("поток");
    table.settle().expect("старт");
    thread::sleep(LIMIT * 3);
    table.settle().expect("часы стоят");
    assert!(polls.try_recv().is_err(), "настоящее время предел не двигает");
    time.advance(LIMIT);
    table.settle().expect("предел");
    assert_eq!(polls.try_recv().expect("вышел по пределу"), "TimedOut");

    rig.offer_result(1_000, 0);
    rig.offer_frame(1_000, 0);
    table.settle().expect("шаг");
    assert_eq!(polls.try_recv().expect("кадр в том же шаге"), "кадр 1000");
}
