//! Очередь ходов: порядок не зависит от скорости потоков, пределы — от настоящих часов, застрявший назван по имени.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use super::table::{DismissOnDrop, TurnError, TurnLimits, TurnTable};
use super::{Wait, driven_by_steps, join, recv, recv_timeout, spawn};
use crate::clock::{BoottimeNanos, MonotonicNanos};
use crate::time_source::fake::ManualTimeSource;

const LIMITS: TurnLimits = TurnLimits {
    longest_turn: Duration::from_secs(20),
    most_rounds: 1000,
};

fn table_with(limits: TurnLimits) -> (Arc<TurnTable>, Arc<ManualTimeSource>, DismissOnDrop) {
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(1), BoottimeNanos::from_nanos(1));
    let table = TurnTable::new(time.clone(), limits);
    let guard = DismissOnDrop(Arc::clone(&table));
    (table, time, guard)
}

/// Ящик с числом под замком — как ящики приложения.
#[derive(Default)]
struct Parcel {
    content: Mutex<Option<u32>>,
    wake: Condvar,
}

impl Parcel {
    fn put(&self, value: u32) {
        *self.content.lock().expect("ящик") = Some(value);
        self.wake.notify_all();
    }

    fn take(&self) -> u32 {
        let wait = Wait::begin();
        let mut content = self.content.lock().expect("ящик");
        loop {
            if let Some(value) = content.take() {
                return value;
            }
            content = wait.sleep(&self.content, &self.wake, content);
        }
    }
}

/// Три потока получают одно событие и пишут в общий список; `slow` — кто из них медлит.
fn order_with_a_slow_thread(slow: usize) -> Vec<String> {
    let (table, _time, _guard) = table_with(LIMITS);
    let log = Arc::new(Mutex::new(Vec::new()));
    let parcels: Vec<Arc<Parcel>> = (0..3).map(|_| Arc::default()).collect();
    let (threads_log, threads_parcels) = (Arc::clone(&log), parcels.clone());
    let root = table
        .spawn("root", move || {
            for (index, parcel) in threads_parcels.iter().enumerate() {
                let (log, parcel) = (Arc::clone(&threads_log), Arc::clone(parcel));
                spawn(thread::Builder::new().name(format!("worker-{index}")), move || {
                    loop {
                        let value = parcel.take();
                        if index == slow {
                            thread::sleep(Duration::from_millis(15));
                        }
                        log.lock().expect("список").push(format!("{index}:{value}"));
                    }
                })
                .expect("поток");
            }
        })
        .expect("корень");
    table.settle().expect("старт");
    for value in 1..=3 {
        // Обратный порядок подачи: очередь мест сильнее порядка звонков.
        for parcel in parcels.iter().rev() {
            parcel.put(value);
        }
        table.settle().expect("шаг");
    }
    root.join().expect("корень");
    std::mem::take(&mut *log.lock().expect("список"))
}

#[test]
fn threads_answer_in_seat_order_whoever_is_slow() {
    let expected: Vec<String> = (1..=3)
        .flat_map(|value| (0..3).map(move |index| format!("{index}:{value}")))
        .collect();
    for slow in 0..3 {
        assert_eq!(order_with_a_slow_thread(slow), expected, "медлит поток {slow}");
    }
}

#[test]
fn a_chain_of_reactions_ends_within_one_settle() {
    // Ответ одного потока — дело для другого, сидящего раньше: одного круга мало.
    let (table, _time, _guard) = table_with(LIMITS);
    let (first, second) = (Arc::new(Parcel::default()), Arc::new(Parcel::default()));
    let result = Arc::new(Mutex::new(None));
    let (first_in, second_out, seen) = (Arc::clone(&first), Arc::clone(&second), Arc::clone(&result));
    table
        .spawn("ends-chain", move || {
            let value = first_in.take();
            *seen.lock().expect("итог") = Some(value);
        })
        .expect("поток");
    let (second_in, first_out) = (second_out, Arc::clone(&first));
    table
        .spawn("starts-chain", move || first_out.put(second_in.take() + 1))
        .expect("поток");
    table.settle().expect("старт");
    second.put(41);
    table.settle().expect("шаг");
    assert_eq!(*result.lock().expect("итог"), Some(42));
}

#[test]
fn limits_follow_the_drivers_clock_and_not_the_real_one() {
    let (table, time, _guard) = table_with(LIMITS);
    let (_sender, receiver) = mpsc::channel::<()>();
    let outcome = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&outcome);
    table
        .spawn("limited", move || {
            *seen.lock().expect("итог") = Some(recv_timeout(&receiver, Duration::from_millis(10)));
        })
        .expect("поток");
    table.settle().expect("старт");
    thread::sleep(Duration::from_millis(40));
    table.settle().expect("часы стоят");
    assert_eq!(
        *outcome.lock().expect("итог"),
        None,
        "настоящее время предел не двигает"
    );
    time.advance(Duration::from_millis(9));
    table.settle().expect("рано");
    assert_eq!(*outcome.lock().expect("итог"), None);
    time.advance(Duration::from_millis(1));
    table.settle().expect("пора");
    assert_eq!(*outcome.lock().expect("итог"), Some(Err(RecvTimeoutError::Timeout)));
}

#[test]
fn a_thread_joins_its_child_and_reads_its_channel_without_blocking_the_queue() {
    let (table, _time, _guard) = table_with(LIMITS);
    let answer = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&answer);
    table
        .spawn("parent", move || {
            let (sender, receiver) = mpsc::channel();
            let child = spawn(thread::Builder::new(), move || {
                assert!(driven_by_steps(), "место унаследовано");
                sender.send(7).expect("родитель ждёт");
                Wait::begin().pause(Duration::ZERO);
                8
            })
            .expect("поток");
            let received = recv(&receiver).expect("сообщение");
            let returned = join(child).expect("без паники");
            *seen.lock().expect("итог") = Some((received, returned));
        })
        .expect("поток");
    table.settle().expect("тишина");
    assert_eq!(*answer.lock().expect("итог"), Some((7, 8)));
}

#[test]
fn a_thread_sleeping_past_the_queue_is_named() {
    let (table, _time, _guard) = table_with(TurnLimits {
        longest_turn: Duration::from_millis(50),
        most_rounds: 10,
    });
    let (_keep, blocked) = mpsc::channel::<()>();
    table.spawn("stubborn", move || blocked.recv().is_err()).expect("поток");
    let Err(TurnError::TurnNotReturned { thread, .. }) = table.settle() else {
        panic!("застрявший поток не замечен");
    };
    assert_eq!(thread, "stubborn");
}

#[test]
fn threads_that_never_settle_are_named() {
    let (table, _time, _guard) = table_with(TurnLimits {
        longest_turn: Duration::from_secs(20),
        most_rounds: 25,
    });
    let stop = Arc::new(AtomicBool::new(false));
    let seen_stop = Arc::clone(&stop);
    table
        .spawn("restless", move || {
            while !seen_stop.load(Ordering::SeqCst) {
                // Каждый раз новое ожидание: «нашёл дело».
                Wait::begin().pause(Duration::from_millis(1));
            }
        })
        .expect("поток");
    let error = table.settle().expect_err("тишины нет");
    stop.store(true, Ordering::SeqCst);
    assert_eq!(
        error,
        TurnError::NeverSettles {
            rounds: 25,
            busy: "restless".to_owned()
        }
    );
}

#[test]
fn a_glance_into_an_empty_channel_is_not_work() {
    let (table, time, _guard) = table_with(TurnLimits {
        longest_turn: Duration::from_secs(20),
        most_rounds: 25,
    });
    let (sender, receiver) = mpsc::channel::<u32>();
    let seen = Arc::new(Mutex::new(None));
    let result = Arc::clone(&seen);
    table
        .spawn("glances", move || {
            let idle = Wait::begin();
            loop {
                if let Ok(value) = recv_timeout(&receiver, Duration::ZERO) {
                    *result.lock().expect("итог") = Some(value);
                    return;
                }
                idle.pause(Duration::from_millis(1));
            }
        })
        .expect("поток");
    table.settle().expect("холостой опрос — тишина");
    time.advance(Duration::from_secs(1));
    sender.send(3).expect("поток ждёт");
    table.settle().expect("тишина");
    assert_eq!(*seen.lock().expect("итог"), Some(3));
}

#[test]
fn a_limit_begun_under_the_driver_still_runs_out_after_the_dismissal() {
    let (table, _time, _guard) = table_with(TurnLimits {
        longest_turn: Duration::from_secs(20),
        most_rounds: 25,
    });
    let asleep = Arc::new((Mutex::new(()), Condvar::new()));
    let shared = Arc::clone(&asleep);
    let (done, finished) = mpsc::channel();
    table
        .spawn("limited", move || {
            let wait = Wait::begin_limited(Duration::from_millis(30));
            let (mutex, wake) = &*shared;
            let mut guard = mutex.lock().expect("замок");
            while !wait.expired() {
                guard = wait.sleep(mutex, wake, guard);
            }
            drop(guard);
            done.send(()).expect("тест ждёт");
        })
        .expect("поток");
    table.settle().expect("поток спит");
    // Часы водителя стоят: сам предел не наступит.
    assert!(finished.try_recv().is_err());
    table.dismiss();
    finished
        .recv_timeout(Duration::from_secs(20))
        .expect("после роспуска предел идёт по настоящим часам");
}

#[test]
fn a_panicking_thread_returns_its_turn() {
    let (table, _time, _guard) = table_with(LIMITS);
    let thread = table.spawn("falls", || panic!("намеренно")).expect("поток");
    table.settle().expect("ход вернулся");
    assert!(thread.join().is_err());
}

#[test]
fn after_dismissal_threads_live_their_usual_life() {
    let (table, _time, _guard) = table_with(LIMITS);
    let parcel = Arc::new(Parcel::default());
    let taken = Arc::clone(&parcel);
    let thread = table.spawn("freed", move || taken.take()).expect("поток");
    table.settle().expect("ждёт");
    table.dismiss();
    parcel.put(5);
    assert_eq!(thread.join().expect("без паники"), 5);
    assert_eq!(table.settle(), Err(TurnError::Dismissed));
}

#[test]
fn outside_the_queue_waiting_is_real() {
    assert!(!driven_by_steps());
    let (_keep, receiver) = mpsc::channel::<()>();
    let limit = Duration::from_millis(15);
    let started = std::time::Instant::now();
    assert_eq!(recv_timeout(&receiver, limit), Err(RecvTimeoutError::Timeout));
    assert!(started.elapsed() >= limit);
}
