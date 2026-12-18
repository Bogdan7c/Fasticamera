//! Замер замка хаба: путь камеры и путь рендера/рекордера считаются раздельно (E101).

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::support::{Rig, latest_wins_config, queue_only};
use crate::lock_timing::LOCK_HISTOGRAM_BUCKETS;
use crate::stream::{LosslessPoll, ViewfinderPoll};

#[test]
fn camera_path_counts_wait_and_hold_for_every_offered_frame_and_result() {
    let rig = Rig::new(latest_wins_config());
    let before = rig.stream.hub_lock_counters();

    rig.offer_frame(1_000, 0);
    rig.offer_result(1_000, 1);
    rig.offer_frame(2_000, 2);

    let after = rig.stream.hub_lock_counters();
    assert_eq!(
        after.camera_wait.samples - before.camera_wait.samples,
        3,
        "два кадра и один результат"
    );
    assert_eq!(after.camera_hold.samples - before.camera_hold.samples, 3);
    assert_eq!(
        after.camera_hold.micros_log2_histogram.iter().sum::<u64>(),
        after.camera_hold.samples,
        "каждый проход попал ровно в одну ячейку гистограммы"
    );
    assert!(after.camera_hold.total_nanos >= after.camera_hold.max_nanos);
    assert_eq!(
        after.consumers_hold.samples, before.consumers_hold.samples,
        "рендер и рекордер здесь не ходили"
    );
}

#[test]
fn render_and_recorder_paths_are_counted_separately_from_the_camera() {
    let mut rig = Rig::new(latest_wins_config());
    let consumer = rig.stream.attach_lossless_consumer(queue_only(2));
    rig.restart();
    consumer.start_receiving();
    let before = rig.stream.hub_lock_counters();

    // Рендер: опрос видоискателя. Рекордер: ожидание кадра (пустая очередь, ноль ожидания).
    assert!(matches!(
        rig.stream.viewfinder().poll_for_vsync(rig.at(0)),
        ViewfinderPoll::NoNewFrame
    ));
    assert!(matches!(consumer.wait_next(Duration::ZERO), LosslessPoll::TimedOut));

    let after = rig.stream.hub_lock_counters();
    assert_eq!(after.consumers_wait.samples - before.consumers_wait.samples, 2);
    assert_eq!(after.consumers_hold.samples - before.consumers_hold.samples, 2);
    assert_eq!(
        after.camera_wait.samples, before.camera_wait.samples,
        "камера не ходила"
    );
}

#[test]
fn waiting_recorder_is_measured_once_per_wait_not_for_its_sleep() {
    let mut rig = Rig::new(latest_wins_config());
    let consumer = rig.stream.attach_lossless_consumer(queue_only(2));
    rig.restart();
    consumer.start_receiving();
    let before = rig.stream.hub_lock_counters();

    // Ожидание 30 мс на пустой очереди: сон на Condvar — не удержание замка.
    assert!(matches!(
        consumer.wait_next(Duration::from_millis(30)),
        LosslessPoll::TimedOut
    ));

    let after = rig.stream.hub_lock_counters();
    assert_eq!(after.consumers_hold.samples - before.consumers_hold.samples, 1);
    assert!(
        after.consumers_hold.max_nanos < 30_000_000,
        "30 мс сна замком не считаются: удержание {} нс",
        after.consumers_hold.max_nanos
    );
}

#[test]
fn lock_held_by_a_consumer_shows_up_as_camera_wait_and_consumer_hold() {
    let rig = Rig::new(latest_wins_config());
    let before = rig.stream.hub_lock_counters();
    let hold_for = Duration::from_millis(40);

    let (inside_lock, wait_for_inside) = mpsc::channel();
    let holder = {
        let stream = rig.stream.clone();
        thread::spawn(move || {
            // Проход под замком хаба роли «остальные» (как у рендера), который нарочно держит замок.
            stream.hub.with_state(|_, _| {
                inside_lock.send(()).expect("главный поток ждёт");
                thread::sleep(hold_for);
            });
        })
    };
    wait_for_inside.recv().expect("держатель вошёл под замок");
    // Камера приходит, пока замок занят: её ожидание — почти всё время удержания.
    rig.offer_frame(1_000, 0);
    holder.join().expect("поток держателя");

    let after = rig.stream.hub_lock_counters();
    let camera_waited = Duration::from_nanos(after.camera_wait.max_nanos);
    assert!(
        camera_waited >= Duration::from_millis(10),
        "камера ждала {camera_waited:?}"
    );
    let consumer_held = Duration::from_nanos(after.consumers_hold.max_nanos);
    assert!(consumer_held >= hold_for, "держатель держал {consumer_held:?}");
    // Долгое ожидание легло в старшие ячейки гистограммы (≥ 8 мс), а не в нулевую.
    let long_waits: u64 = after.camera_wait.micros_log2_histogram[14..LOCK_HISTOGRAM_BUCKETS]
        .iter()
        .sum();
    assert_eq!(
        long_waits - before.camera_wait.micros_log2_histogram[14..].iter().sum::<u64>(),
        1
    );
}
