//! Потребность пула взведённого видеопути (FixB2 #6): шаги видео держат буферы камеры до сигнала GPU, и пул
//! обязан вмещать look-ahead И шаги в полёте. Исчерпание пула остаётся посчитанным (`dropped_pool_exhausted`).

use super::support::{Rig, latest_wins_config};
use crate::config::RawFrameStreamConfig;
use crate::pool::VideoPoolDemand;

/// Типичный взвод стабилизированной записи 60 к/с: look-ahead 8 + 3 слота шагов + 1 запас.
const STABILIZED_60: VideoPoolDemand = VideoPoolDemand {
    look_ahead_frames: 8,
    in_flight_frames: 4,
    queue: crate::config::VideoQueueDemand::PhotoDepth,
};

#[test]
fn armed_demand_enlarges_the_reader_pool_at_the_next_stream_by_look_ahead_plus_in_flight_frames() {
    let mut rig = Rig::new(latest_wins_config());
    let without_video = rig.start.pool.reader_max_images();

    rig.stream.set_video_pool_demand(STABILIZED_60).expect("в пределах");
    // Уже идущий поток не пересобирается: `maxImages` reader-а фиксируется на `begin_stream`.
    assert_eq!(rig.stream.video_pool_demand(), STABILIZED_60);
    rig.restart();

    let pool = rig.start.pool;
    assert_eq!((pool.video_look_ahead, pool.video_in_flight), (8, 4));
    assert_eq!(
        pool.reader_max_images(),
        without_video + 8 + 4,
        "шаги в полёте и look-ahead входят в maxImages"
    );
    assert!(
        pool.reader_max_images() >= pool.viewfinder + STABILIZED_60.look_ahead_frames + 3,
        "хватает на ячейки видоискателя, look-ahead и три слота шагов"
    );
}

#[test]
fn disarming_demand_returns_the_pool_to_the_viewfinder_only_size() {
    let mut rig = Rig::new(latest_wins_config());
    let without_video = rig.start.pool.reader_max_images();
    rig.stream.set_video_pool_demand(STABILIZED_60).expect("в пределах");
    rig.stream
        .set_video_pool_demand(VideoPoolDemand::default())
        .expect("снятие взвода");
    rig.restart();
    assert_eq!(rig.start.pool.reader_max_images(), without_video);
}

#[test]
fn out_of_range_demand_is_rejected_and_changes_neither_value() {
    let rig = Rig::new(latest_wins_config());
    rig.stream
        .set_video_pool_demand(VideoPoolDemand {
            look_ahead_frames: 2,
            in_flight_frames: 3,
            queue: crate::config::VideoQueueDemand::PhotoDepth,
        })
        .expect("в пределах");
    let too_deep = VideoPoolDemand {
        look_ahead_frames: 1,
        in_flight_frames: 9,
        queue: crate::config::VideoQueueDemand::PhotoDepth,
    };
    let error = rig
        .stream
        .set_video_pool_demand(too_deep)
        .expect_err("9 кадров в полёте — за пределом");
    assert!(error.to_string().contains("video_in_flight_frames"), "{error}");
    assert_eq!(
        rig.stream.video_pool_demand(),
        VideoPoolDemand {
            look_ahead_frames: 2,
            in_flight_frames: 3,
            queue: crate::config::VideoQueueDemand::PhotoDepth,
        },
        "отказ не оставляет половину значений"
    );
}

#[test]
fn default_viewfinder_without_recording_pays_no_video_memory() {
    let rig = Rig::new(RawFrameStreamConfig::default());
    assert_eq!(rig.start.pool.video_in_flight, 0);
    assert_eq!(rig.start.pool.video_look_ahead, 0);
}

#[test]
fn pool_starvation_stays_counted_and_is_not_a_camera_loss() {
    let rig = Rig::new(latest_wins_config());
    // Reader сообщил «все буферы на руках»: это посчитано отдельным счётчиком, а не растворено молча.
    rig.producer.note_pool_exhausted(rig.epoch);
    rig.producer.note_pool_exhausted(rig.epoch);
    let counters = rig.stream.counters();
    assert_eq!(counters.dropped_pool_exhausted, 2, "{counters:?}");
    assert_eq!(rig.stream.camera_losses().lost_frames, 0);
}

/// Бюджет 200 мс при 60 к/с: 12 кадров look-ahead — самая глубокая допустимая взведённая спецификация.
#[test]
fn twelve_look_ahead_frames_at_60fps_are_accepted_and_size_the_pool_exactly_while_thirteen_are_rejected() {
    let mut rig = Rig::new(latest_wins_config());
    let without_video = rig.start.pool.reader_max_images();
    let deepest = VideoPoolDemand {
        look_ahead_frames: crate::config::MAX_VIDEO_LOOK_AHEAD_FRAMES,
        in_flight_frames: 4,
        queue: crate::config::VideoQueueDemand::PhotoDepth,
    };
    assert_eq!(deepest.look_ahead_frames, 12, "потолок — 200 мс при 60 к/с");
    rig.stream.set_video_pool_demand(deepest).expect("12 кадров допустимы");
    rig.restart();
    assert_eq!(
        rig.start.pool.reader_max_images(),
        without_video + 12 + 4,
        "пул растёт ровно на глубину спецификации и шаги в полёте"
    );

    let too_deep = VideoPoolDemand {
        look_ahead_frames: 13,
        in_flight_frames: 4,
        queue: crate::config::VideoQueueDemand::PhotoDepth,
    };
    let error = rig
        .stream
        .set_video_pool_demand(too_deep)
        .expect_err("13 кадров — за потолком");
    assert!(error.to_string().contains("video_look_ahead_frames"), "{error}");
    assert_eq!(
        rig.stream.video_pool_demand(),
        deepest,
        "отказ не меняет принятую потребность"
    );

    // Мелкая спецификация платит за себя, а не за потолок: память RAW и нагрев не растут «на всякий случай».
    let mut shallow = Rig::new(latest_wins_config());
    shallow
        .stream
        .set_video_pool_demand(VideoPoolDemand {
            look_ahead_frames: 4,
            in_flight_frames: 4,
            queue: crate::config::VideoQueueDemand::PhotoDepth,
        })
        .expect("в пределах");
    shallow.restart();
    assert_eq!(shallow.start.pool.reader_max_images(), without_video + 4 + 4);
}
