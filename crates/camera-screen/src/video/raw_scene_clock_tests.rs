//! Досчёт времени сцены между снимками службы: разгон и полезная часть идут по часам экрана от момента приёма снимка,
//! на паузе стоят, ниже нуля не опускаются, этап сам не переключают.

use shell_contract::clock::MonotonicNanos;
use video_contract::RecordingState;

use super::raw_scene::{RawSceneFacts, RawScenePhase};
use super::{VideoFacts, VideoScreenState};

fn at_ms(milliseconds: i64) -> MonotonicNanos {
    MonotonicNanos::from_nanos(milliseconds * 1_000_000)
}

fn facts(recording_state: RecordingState, phase: RawScenePhase, useful_remaining_us: u64) -> VideoFacts {
    VideoFacts {
        recording_state,
        raw_scene: Some(RawSceneFacts {
            phase,
            useful_remaining_us,
        }),
        ..VideoFacts::default()
    }
}

#[test]
fn the_warm_up_counts_down_from_the_moment_the_snapshot_was_accepted_and_stops_at_zero() {
    let mut video = VideoScreenState::new();
    video.accept_facts(
        facts(
            RecordingState::Recording,
            RawScenePhase::WarmingUp {
                remaining_us: 2_100_000,
            },
            16_000_000,
        ),
        at_ms(1_000),
    );

    let after = |milliseconds| video.raw_scene_at(at_ms(milliseconds)).expect("сцена идёт");

    assert_eq!(
        after(1_000).phase,
        RawScenePhase::WarmingUp {
            remaining_us: 2_100_000
        }
    );
    assert_eq!(
        after(1_500).phase,
        RawScenePhase::WarmingUp {
            remaining_us: 1_600_000
        }
    );
    assert_eq!(
        after(1_500).useful_remaining_us,
        16_000_000,
        "в разгоне полезная часть не тратится"
    );
    assert_eq!(
        after(9_000).phase,
        RawScenePhase::WarmingUp { remaining_us: 0 },
        "ниже нуля не уходит, этап сам не переключается"
    );
}

#[test]
fn the_useful_part_counts_down_and_a_new_snapshot_restarts_the_count() {
    let mut video = VideoScreenState::new();
    video.accept_facts(
        facts(RecordingState::Recording, RawScenePhase::Recording, 14_000_000),
        at_ms(0),
    );
    assert_eq!(
        video.raw_scene_at(at_ms(2_000)).expect("идёт").useful_remaining_us,
        12_000_000
    );
    assert_eq!(video.raw_scene_at(at_ms(99_000)).expect("идёт").useful_remaining_us, 0);

    // Служба прислала свежее значение: счёт идёт от него и от нового момента приёма.
    video.accept_facts(
        facts(RecordingState::Recording, RawScenePhase::Recording, 10_000_000),
        at_ms(5_000),
    );
    assert_eq!(
        video.raw_scene_at(at_ms(6_000)).expect("идёт").useful_remaining_us,
        9_000_000
    );
}

#[test]
fn a_paused_scene_stands_still() {
    let mut video = VideoScreenState::new();
    video.accept_facts(
        facts(RecordingState::Paused, RawScenePhase::Recording, 14_000_000),
        at_ms(0),
    );
    assert_eq!(
        video.raw_scene_at(at_ms(60_000)).expect("идёт").useful_remaining_us,
        14_000_000,
        "на паузе время не идёт"
    );
}

#[test]
fn without_scene_facts_there_is_nothing_to_count() {
    let mut video = VideoScreenState::new();
    video.accept_facts(VideoFacts::default(), at_ms(0));
    assert_eq!(video.raw_scene_at(at_ms(1_000)), None);
}
