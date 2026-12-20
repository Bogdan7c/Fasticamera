//! Названные потери окна «взгляда вперёд» (sim-04d, пункт 2): стабилизатор с настоящим журналом, кадры двух сторон
//! камеры в одном потоке. Проверяется результат: каждый поданный кадр либо вышел, либо назван выбросом, либо ещё
//! в окне, и третьего не бывает.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "тест")]

use std::collections::BTreeSet;
use std::sync::atomic::AtomicU64;

use camera_contract::frame_passport::FrameSequence;
use frame_journal::{JournalDesired, LayerSet};

use super::tests::{TrackedLease, chain_spec_for, meta_at};
use super::*;
use crate::vulkan_backend::camera::journal::stabilization::{SharedGyroCursor, StabilizerInstance};
use crate::vulkan_backend::camera::journal::test_probe::JournalProbe;

fn config() -> VideoStabilizationAttachConfig {
    VideoStabilizationAttachConfig {
        mode: StabilizationMode::Action,
        look_ahead_frames: 3,
        horizon_behavior: HorizonBehavior::Disabled,
        ois_mode: OisCompensationMode::HybridWithOis,
        horizon_crop_policy: video_stabilization::HorizonLevelingCropPolicy::NoUpscale,
        ..Default::default()
    }
}

fn lease(seq: u64) -> TrackedLease {
    TrackedLease {
        frame_seq: seq,
        rendered: Arc::new(AtomicU64::new(0)),
        released_unused: Arc::new(AtomicU64::new(0)),
        finished: false,
    }
}

fn meta_of(seq: u64, facing: LensFacing) -> StabilizerFrameMeta {
    StabilizerFrameMeta {
        sequence: FrameSequence(seq),
        lens_facing: facing,
        ..meta_at(i64::try_from(seq + 1).unwrap() * 16_666_667)
    }
}

#[test]
fn a_facing_change_without_a_stream_end_names_every_frame_the_planner_drops() {
    // Журнал с базой без слоёв: имена выбросов пишутся при любом включённом журнале.
    let probe = JournalProbe::recording_with(
        "stab-facing-discards",
        JournalDesired::enabled(LayerSet::empty()),
        JournalProbe::quick_config(),
    );
    let config = config();
    let mut core = StabilizerCore::<TrackedLease>::new(
        config,
        chain_spec_for(&config),
        None,
        None,
        None,
        ActiveWarpGridSlot::default(),
    )
    .unwrap()
    .with_journal(
        probe.sink(),
        StabilizerInstance::numbered(1),
        SharedGyroCursor::default(),
    );

    // 8 кадров задней камеры, затем 8 кадров фронтальной в том же потоке (обмен ролями без ухода потока).
    let mut emitted = BTreeSet::new();
    for seq in 0..16_u64 {
        let facing = if seq < 8 { LensFacing::Back } else { LensFacing::Front };
        if let StabilizeIngest::Ready { lease, .. } = core.ingest_frame(lease(seq), &meta_of(seq, facing), None) {
            emitted.insert(lease.frame_seq);
            lease.finish_render();
        }
    }
    let still_in_window: BTreeSet<u64> = core.abort_and_release().iter().map(|frame| frame.seq).collect();
    let file = probe.finish();
    let discarded: BTreeSet<u64> = file
        .events("frame_discarded")
        .iter()
        .map(|record| record["seq"].as_u64().expect("seq"))
        .collect();

    assert!(
        file.events("frame_lost").is_empty(),
        "кадры окна не вытеснены переполнением под видом потери: {:?}",
        file.events("frame_lost")
    );
    assert!(
        !discarded.is_empty(),
        "смена стороны выбросила кадры окна, и они названы"
    );
    assert!(
        file.events("frame_discarded")
            .iter()
            .all(|record| record["cause"] == "facing_changed" && record["place"] == "stabilizer_look_ahead"),
        "причина — смена стороны, место — окно взгляда вперёд"
    );
    // Разбиение: вышел, выброшен или ещё в окне — ровно одно из трёх для каждого кадра.
    let all: BTreeSet<u64> = (0..16).collect();
    let union: BTreeSet<u64> = emitted
        .iter()
        .chain(&discarded)
        .chain(&still_in_window)
        .copied()
        .collect();
    assert_eq!(union, all, "ни один кадр не пропал без имени");
    assert_eq!(
        emitted.len() + discarded.len() + still_in_window.len(),
        16,
        "и ни один кадр не посчитан дважды: вышло {emitted:?}, выброшено {discarded:?}, в окне {still_in_window:?}"
    );
}
