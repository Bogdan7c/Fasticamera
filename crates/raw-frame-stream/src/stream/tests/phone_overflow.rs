//! Темп «как на телефоне» (E51, пошаговый прогон на ПК): названный заранее кадр публикуется всем потребителям, а из
//! очереди видоискателя уходит переполнением — именно он, а не старейший.

use camera_contract::capture_result::SensorTimestamp;

use super::jitter_buffer::{arrive, tick};
use super::support::{Rig, jitter_buffer_config};
use crate::stream::OverflowedFrame;
use crate::viewfinder_pacing::{ViewfinderPacing, ViewfinderPacingSwitch};

fn every_frame_rig() -> Rig {
    let rig = Rig::new(jitter_buffer_config());
    assert_eq!(
        rig.stream.viewfinder().set_pacing(ViewfinderPacing::EveryFrame),
        ViewfinderPacingSwitch::Switched
    );
    rig
}

fn expect_overflow(rig: &Rig, timestamp: i64) {
    rig.stream
        .producer()
        .expect_viewfinder_overflow(rig.start.epoch, SensorTimestamp::from_nanos(timestamp));
}

#[test]
fn the_named_frame_overflows_while_older_queued_frames_stay() {
    let rig = every_frame_rig();
    arrive(&rig, 1_000);
    expect_overflow(&rig, 2_000);
    arrive(&rig, 2_000);

    let state = rig.stream.viewfinder().take_queue_state();
    assert_eq!(state.queued_frames, 1, "старый кадр остался в очереди");
    assert_eq!(
        state.overflowed,
        vec![OverflowedFrame {
            sequence: 1,
            sensor_timestamp_ns: 2_000,
            camera_lost_before: 0
        }]
    );
    assert!(rig.log.is_returned(2_000), "буфер вернулся камере");
    let counters = rig.stream.counters();
    assert_eq!(
        (counters.frames_published, counters.dropped_jitter_overflow),
        (2, 1),
        "кадр опубликован обычным путём и посчитан переполнением"
    );
    assert_eq!(tick(&rig), Some(1_000));
    assert_eq!(tick(&rig), None, "выброшенный кадр рендеру не выдаётся");

    // Ожидание разовое: следующий кадр идёт как обычно.
    arrive(&rig, 3_000);
    assert_eq!(tick(&rig), Some(3_000));
}

#[test]
fn an_expectation_for_another_epoch_changes_nothing() {
    let mut rig = every_frame_rig();
    let old_epoch = rig.start.epoch;
    rig.restart();
    rig.stream
        .producer()
        .expect_viewfinder_overflow(old_epoch, SensorTimestamp::from_nanos(1_000));
    arrive(&rig, 1_000);
    assert_eq!(tick(&rig), Some(1_000));
    assert_eq!(rig.stream.counters().dropped_jitter_overflow, 0);
}
