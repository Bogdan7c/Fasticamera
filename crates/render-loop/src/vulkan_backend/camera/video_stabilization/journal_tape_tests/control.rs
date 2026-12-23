//! Управляющие вызовы стабилизатора (`stab_control`) и настройки при старте записи и сцены (`stab_config`).

use frame_journal::input_reader::{JournalInput, JournalInputs, parse_journal_inputs};
use frame_journal::record::{FrameLostReason, QueueOverflowInput};
use serde_json::json;
use video_stabilization::VideoOrientationHint;

use super::super::*;
use super::rig::{INSTANCE, Rig, Scenario};
use crate::vulkan_backend::camera::journal::loss::{FrameLoss, emit_frame_lost};
use crate::vulkan_backend::camera::look_ahead::QueuedFrameKey;

#[test]
fn control_calls_are_recorded_in_order_with_the_frame_they_precede() {
    let mut rig = Scenario::new(10).start();
    for _ in 0..3 {
        rig.feed_next_frame();
    }
    // Поворот телефона до записи: переезд «верха» начат.
    rig.core.set_live_orientation(VideoOrientationHint::Portrait90);
    // Повтор той же ориентации ничего не меняет в стабилизаторе и записью не становится.
    rig.core.set_live_orientation(VideoOrientationHint::Portrait90);
    rig.feed_next_frame();
    // Подключение кодера: заморозка и повтор настроек.
    rig.core
        .freeze_orientation_for_recording(VideoOrientationHint::ReverseLandscape180);
    rig.feed_next_frame();
    // Поворот во время записи откладывается и записью не становится.
    rig.core.set_live_orientation(VideoOrientationHint::Landscape0);
    // Кодер ушёл: заморозка снята, отложенный поворот применён.
    rig.core.release_orientation_after_recording();
    rig.feed_next_frame();
    // Сброс очереди look-ahead (поток камеры ушёл).
    rig.core.abort_and_release();
    rig.feed_next_frame();
    let outcome = rig.finish();

    let controls: Vec<serde_json::Value> = outcome
        .file
        .of_kind("stab_control")
        .into_iter()
        .map(|record| {
            json!({
                "op": record["op"],
                "orientation": record.get("orientation").cloned().unwrap_or_default(),
                "before": record["before_frame_id"],
            })
        })
        .collect();
    assert_eq!(
        controls,
        vec![
            json!({"op": "orientation_live", "orientation": "portrait90", "before": 4}),
            json!({"op": "orientation_freeze", "orientation": "reverse_landscape180", "before": 5}),
            json!({"op": "orientation_release", "orientation": null, "before": 6}),
            json!({"op": "orientation_live", "orientation": "landscape0", "before": 6}),
            json!({"op": "reset", "orientation": null, "before": 7}),
            json!({"op": "dropped", "orientation": null, "before": 8}),
        ]
    );
}

#[test]
fn recording_start_repeats_the_config_the_stabilizer_runs_with() {
    let mut rig = Scenario::new(6).start();
    for _ in 0..3 {
        rig.feed_next_frame();
    }
    rig.core
        .freeze_orientation_for_recording(VideoOrientationHint::Portrait90);
    let outcome = rig.finish();
    let configs = outcome.file.of_kind("stab_config");
    let reasons: Vec<&str> = configs
        .iter()
        .map(|record| record["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, vec!["created", "recording_start"]);
    for record in &configs {
        assert_eq!(record["instance"], INSTANCE);
    }
    let at_start: StabilizerConfigSpec = serde_json::from_value(configs[1]["spec"].clone()).unwrap();
    assert_eq!(
        at_start, outcome.spec,
        "настройки при старте записи — те, с которыми стабилизатор работает"
    );
}

#[test]
fn scene_start_repeats_the_config_so_the_scene_journal_alone_can_replay_the_stabilizer() {
    let mut rig = Scenario::new(6).start();
    for _ in 0..3 {
        rig.feed_next_frame();
    }
    // Старт RAW-сцены: долгая память дрейфа сброшена, в журнал сцены должны попасть настройки.
    rig.core.reset_drift_memory();
    rig.feed_next_frame();
    let outcome = rig.finish();
    let configs = outcome.file.of_kind("stab_config");
    let reasons: Vec<&str> = configs
        .iter()
        .map(|record| record["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, vec!["created", "scene_start"]);
    assert_eq!(configs[1]["instance"], INSTANCE);
    let at_scene_start: StabilizerConfigSpec = serde_json::from_value(configs[1]["spec"].clone()).unwrap();
    assert_eq!(
        at_scene_start, outcome.spec,
        "настройки на старте сцены — те, с которыми стабилизатор работает"
    );
}

#[test]
fn a_new_stabilizer_instance_is_told_apart_from_the_previous_one_by_its_number() {
    use crate::vulkan_backend::camera::journal::stabilization::{SharedGyroCursor, StabilizerInstance};
    use crate::vulkan_backend::camera::journal::test_probe::JournalProbe;

    let scenario = Scenario::new(0);
    let probe = JournalProbe::recording_with("two-instances", scenario.desired(), JournalProbe::quick_config());
    for number in [4, 5] {
        let config = super::rig::action_config();
        let core = StabilizerCore::<super::super::tests::TrackedLease>::new(
            config,
            super::super::tests::chain_spec_for(&config),
            None,
            None,
            None,
            ActiveWarpGridSlot::default(),
        )
        .unwrap()
        .with_journal(
            probe.sink(),
            StabilizerInstance::numbered(number),
            SharedGyroCursor::default(),
        );
        drop(core);
    }
    let file = probe.finish();
    let numbers = |kind: &str| -> Vec<u64> {
        file.of_kind(kind)
            .iter()
            .map(|record| record["instance"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(
        numbers("stab_config"),
        vec![4, 5],
        "каждое создание — своя запись настроек со своим номером"
    );
    assert_eq!(
        numbers("stab_control"),
        vec![4, 5],
        "и каждое снятие — своя запись `dropped`"
    );
}

#[test]
fn a_look_ahead_overflow_is_journaled_with_its_place_and_only_the_camera_queue_loss_is_an_input() {
    let mut rig = Scenario::new(2).start();
    rig.feed_all_frames();
    // Переполнение очереди камеры — тем же писателем, что у потока рендера; переполнение окна — путём стабилизатора.
    emit_frame_lost(
        &rig.probe.sink(),
        FrameLoss::new(FrameLostReason::QueueOverflow)
            .with_seq(11)
            .with_sensor_ns(110),
    );
    rig.core.report_evicted_frames(&[QueuedFrameKey {
        seq: 12,
        sensor_ns: 120,
    }]);
    let Rig { core, probe, .. } = rig;
    drop(core);
    let (file, text) = probe.finish_with_text();

    let losses: Vec<_> = file
        .events("frame_lost")
        .into_iter()
        .map(|event| (event["seq"].clone(), event.get("place").cloned()))
        .collect();
    assert_eq!(
        losses,
        [(json!(11), None), (json!(12), Some(json!("stabilizer_look_ahead")))]
    );
    let JournalInputs::Available { lines, .. } = parse_journal_inputs(&text).unwrap() else {
        panic!("ждали входы");
    };
    let overflows: Vec<_> = lines
        .into_iter()
        .filter_map(|line| match line.input {
            JournalInput::QueueOverflow(lost) => Some(lost),
            _ => None,
        })
        .collect();
    assert_eq!(
        overflows,
        [QueueOverflowInput {
            seq: Some(11),
            sensor_ns: Some(110),
        }]
    );
}
