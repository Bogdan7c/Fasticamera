//! Холостой опрос за очередью ходов: пустые круги отдают ход, принесённое обрабатывается за один `settle`.

use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::fake::ManualTimeSource;
use shell_contract::turns::table::{DismissOnDrop, TurnLimits, TurnTable};

use super::StepPoll;

const LIVE_WAIT: Duration = Duration::from_millis(4);

#[test]
fn an_idle_poll_loop_settles_and_takes_everything_that_arrived_between_steps() {
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
    let table = TurnTable::new(
        time,
        TurnLimits {
            longest_turn: Duration::from_secs(20),
            most_rounds: 100,
        },
    );
    let _dismiss = DismissOnDrop(Arc::clone(&table));
    let (sender, receiver) = mpsc::channel::<u32>();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let taken = Arc::clone(&seen);
    let worker = table
        .spawn("poller", move || {
            let mut poll = StepPoll::begin();
            loop {
                poll.next_round(LIVE_WAIT);
                assert_eq!(poll.port_wait(LIVE_WAIT), Duration::ZERO, "внутри порта не спят");
                match receiver.try_recv() {
                    Ok(value) => {
                        taken.lock().expect("список").push(value);
                        poll.note_progress();
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => break,
                }
            }
        })
        .expect("поток");

    table.settle().expect("пустой опрос успокаивается");
    for value in [1, 2, 3] {
        sender.send(value).expect("поток жив");
    }
    table.settle().expect("шаг");
    assert_eq!(*seen.lock().expect("список"), [1, 2, 3]);

    drop(sender);
    table.settle().expect("конец");
    worker.join().expect("без паники");
}

#[test]
fn outside_the_queue_the_port_keeps_its_live_wait() {
    let poll = StepPoll::begin();
    assert_eq!(poll.port_wait(LIVE_WAIT), LIVE_WAIT);
}
