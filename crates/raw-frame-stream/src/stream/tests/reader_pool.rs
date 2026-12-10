//! Пул reader-а в лизинге: потребитель (кэш импортов рендера) берёт размер пула у самого кадра и следует за
//! перезапуском потока, взводом видеопути и обменом с тёплой эпохой без отдельных команд.

use std::sync::Arc;

use camera_contract::geometry::PixelSize;
use camera_contract::raw_format::RawFormat;

use super::support::{Rig, latest_wins_config, passport};
use crate::pool::VideoPoolDemand;
use crate::stream::{StandbyBegin, StreamStart, ViewfinderPoll};

/// Типичный взвод стабилизированной записи 60 к/с: look-ahead 8 + 3 слота шагов + 1 запас.
const STABILIZED_60: VideoPoolDemand = VideoPoolDemand {
    look_ahead_frames: 8,
    in_flight_frames: 4,
    queue: crate::config::VideoQueueDemand::PhotoDepth,
};

/// Публикует один кадр показываемой эпохи и берёт его из видоискателя.
fn shown_frame(rig: &Rig, timestamp: i64, millis: u64) -> crate::RawFrameLease {
    rig.offer_result(timestamp, millis);
    rig.offer_frame(timestamp, millis);
    match rig.stream.viewfinder().poll_for_vsync(rig.at(millis)) {
        ViewfinderPoll::NewFrame(lease) => lease,
        other => panic!("ожидался кадр видоискателя, пришло {other:?}"),
    }
}

fn begin_standby(rig: &Rig) -> StreamStart {
    let passport = Arc::new(passport(RawFormat::Raw10, PixelSize::new(4096, 3072)));
    match rig.producer.begin_standby_stream(passport) {
        StandbyBegin::Started(start) => start,
        other => panic!("тёплая эпоха должна начаться, а не {other:?}"),
    }
}

#[test]
fn a_leased_frame_reports_the_epoch_and_max_images_of_the_reader_it_came_from() {
    let rig = Rig::new(latest_wins_config());
    let lease = shown_frame(&rig, 1_000, 0);

    let pool = lease.reader_pool();
    assert_eq!(pool.epoch(), rig.start.epoch);
    assert_eq!(
        pool.max_images(),
        rig.start.pool.reader_max_images(),
        "лизинг сообщает ровно то число, что ушло в maxImages reader-а"
    );
    lease.release_unused();
}

#[test]
fn the_reported_pool_follows_a_video_demand_applied_at_the_next_stream_start() {
    let mut rig = Rig::new(latest_wins_config());
    let before = rig.start.pool.reader_max_images();
    let first = shown_frame(&rig, 1_000, 0);
    assert_eq!(first.reader_pool().max_images(), before);
    first.release_unused();

    rig.stream.set_video_pool_demand(STABILIZED_60).expect("в пределах");
    rig.restart();
    let second = shown_frame(&rig, 2_000, 1);

    assert_eq!(
        second.reader_pool().epoch(),
        rig.start.epoch,
        "новая эпоха — новый reader"
    );
    assert_eq!(
        second.reader_pool().max_images(),
        before + STABILIZED_60.look_ahead_frames + STABILIZED_60.in_flight_frames,
        "взвод видеопути растит пул, и кадр об этом сообщает"
    );
    second.release_unused();
}

#[test]
fn promotion_switches_the_reported_pool_to_the_promoted_reader_and_back() {
    let rig = Rig::new(latest_wins_config());
    let shown_pool_size = rig.start.pool.reader_max_images();
    // Тёплая начинается ПОСЛЕ взвода: её reader глубже показываемого.
    rig.stream.set_video_pool_demand(STABILIZED_60).expect("в пределах");
    let standby = begin_standby(&rig);
    let standby_pool_size = standby.pool.reader_max_images();
    assert!(standby_pool_size > shown_pool_size, "условие теста: пулы разные");

    rig.producer.promote_standby(standby.epoch);
    rig.producer
        .offer_capture_result(standby.epoch, super::support::result_for(5_000), rig.at(0));
    rig.producer.offer_frame(standby.epoch, rig.frame(5_000), rig.at(0));
    let ViewfinderPoll::NewFrame(promoted) = rig.stream.viewfinder().poll_for_vsync(rig.at(1)) else {
        panic!("кадр обменянной эпохи должен дойти до видоискателя");
    };
    assert_eq!(promoted.reader_pool().epoch(), standby.epoch);
    assert_eq!(promoted.reader_pool().max_images(), standby_pool_size);
    promoted.release_unused();

    // Обратный обмен: бывшая показываемая (она стала тёплой) возвращает свой прежний, меньший пул.
    rig.producer.promote_standby(rig.epoch);
    rig.producer
        .offer_capture_result(rig.epoch, super::support::result_for(6_000), rig.at(2));
    rig.producer.offer_frame(rig.epoch, rig.frame(6_000), rig.at(2));
    let ViewfinderPoll::NewFrame(returned) = rig.stream.viewfinder().poll_for_vsync(rig.at(3)) else {
        panic!("кадр вернувшейся эпохи должен дойти до видоискателя");
    };
    assert_eq!(returned.reader_pool().epoch(), rig.epoch);
    assert_eq!(returned.reader_pool().max_images(), shown_pool_size);
    returned.release_unused();
}
