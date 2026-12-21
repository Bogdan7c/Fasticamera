//! `viewfinder_room`: сколько кадров очередь видоискателя примет без вытеснения — для каждой из трёх политик.
//!
//! Проверка по результату: сколько сказано «влезет», столько и предлагается — и ни один кадр не вытеснен; один
//! сверх того — вытеснен.

use std::time::Instant;

use super::support::{Rig, jitter_buffer_config, latest_wins_config};
use crate::stream::{StandbyBegin, StreamEpoch, ViewfinderPoll};
use crate::viewfinder_pacing::ViewfinderPacing;

/// Кадр со своим результатом: сразу опубликован и лежит в очереди.
fn arrive(rig: &Rig, timestamp: i64) {
    rig.offer_result(timestamp, 0);
    rig.offer_frame(timestamp, 0);
}

fn room(rig: &Rig) -> usize {
    rig.producer
        .viewfinder_room(rig.epoch)
        .expect("показываемая эпоха отвечает числом")
        .free
}

fn occupied(rig: &Rig) -> usize {
    rig.producer
        .viewfinder_room(rig.epoch)
        .expect("показываемая эпоха отвечает числом")
        .occupied
}

fn taken(rig: &Rig) -> bool {
    matches!(
        rig.stream.viewfinder().poll_for_vsync(Instant::now()),
        ViewfinderPoll::NewFrame(_)
    )
}

/// Всё, что вытеснило бы кадр из очереди: замена самым новым и переполнение буфера.
fn evicted(rig: &Rig) -> u64 {
    let counters = rig.stream.counters();
    counters.dropped_superseded + counters.dropped_jitter_overflow
}

/// Заполняет ровно на `room`, убеждается, что всё цело, и что следующий кадр уже кого-то вытесняет.
fn fill_to_the_limit(rig: &Rig, expected: usize) {
    assert_eq!(room(rig), expected);
    for index in 0..expected {
        arrive(rig, 1_000 * (i64::try_from(index).expect("мало кадров") + 1));
    }
    assert_eq!(room(rig), 0);
    assert_eq!(evicted(rig), 0, "в пределах названного числа не вытеснен никто");
    arrive(rig, 100_000);
    assert_eq!(evicted(rig), 1, "сверх названного числа кадр вытесняет прежний");
    assert_eq!(room(rig), 0);
}

#[test]
fn latest_wins_holds_exactly_one_frame() {
    let rig = Rig::new(latest_wins_config());
    fill_to_the_limit(&rig, 1);
    assert!(taken(&rig));
    assert_eq!(room(&rig), 1, "забранный кадр освобождает место");
    assert_eq!(occupied(&rig), 0);
}

#[test]
fn jitter_buffer_holds_its_max_queued() {
    let rig = Rig::new(jitter_buffer_config());
    fill_to_the_limit(&rig, 2);
    assert!(taken(&rig));
    assert_eq!(room(&rig), 1);
    assert_eq!(occupied(&rig), 1);
}

#[test]
fn every_frame_holds_the_video_queue_depth_of_the_running_stream() {
    let mut config = jitter_buffer_config();
    config.video_queue_depth_frames = 5;
    config.video_queue_demand = crate::config::VideoQueueDemand::VideoDepth;
    let rig = Rig::new(config);
    rig.stream.viewfinder().set_pacing(ViewfinderPacing::EveryFrame);
    fill_to_the_limit(&rig, 5);
}

#[test]
fn a_frame_still_waiting_for_its_result_already_occupies_a_place() {
    let rig = Rig::new(jitter_buffer_config());
    rig.offer_frame(1_000, 0);
    assert_eq!(room(&rig), 1, "кадр без пары придёт в ту же очередь");
    assert_eq!(occupied(&rig), 1);
    rig.offer_result(1_000, 0);
    assert_eq!(room(&rig), 1);
    assert_eq!(occupied(&rig), 1);
}

#[test]
fn a_queue_widened_mid_stream_still_counts_the_frame_it_holds() {
    let rig = Rig::new(latest_wins_config());
    arrive(&rig, 1_000);
    assert_eq!((room(&rig), occupied(&rig)), (0, 1));
    rig.stream.viewfinder().set_pacing(ViewfinderPacing::EveryFrame);
    assert!(room(&rig) >= 1, "свободное место появилось");
    assert_eq!(occupied(&rig), 1, "а кадр всё ещё не забран");
}

#[test]
fn only_the_shown_epoch_has_a_queue_and_asking_changes_nothing() {
    let rig = Rig::new(jitter_buffer_config());
    let StandbyBegin::Started(standby) = rig
        .producer
        .begin_standby_stream(rig.stream.shown_stream_passport().expect("идущий поток имеет паспорт"))
    else {
        panic!("тёплая эпоха должна начаться");
    };
    let before = rig.stream.counters();
    assert_eq!(rig.producer.viewfinder_room(standby.epoch), None);
    assert_eq!(rig.producer.viewfinder_room(StreamEpoch(777)), None);
    assert_eq!(room(&rig), 2);
    assert_eq!(occupied(&rig), 0);
    assert_eq!(rig.stream.counters(), before);
    rig.producer.end_stream(rig.epoch);
    assert_eq!(
        rig.producer.viewfinder_room(rig.epoch),
        None,
        "законченный поток очереди не имеет"
    );
}
