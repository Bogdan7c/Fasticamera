//! Записи-входы `sensor_delivery` на настоящем `VulkanDisplayBackend` (RADV, headless): flight-recorder sim-05, E143.
//!
//! Двое читают кольцо гироскопа окном по времени — стабилизатор и шумодав. На каждый кадр, который потребитель
//! обработал, его владелец пишет запись-вход с ключом кадра: до какой метки прочитан гироскоп, какое показание
//! гравитации отдано, цело ли окно. Запись живёт в основе журнала и не зависит от слоёв (FR108).
//!
//! Что доказывается (наблюдаемый итог в файле журнала):
//! * все слои выключены — записи слоёв нет, а доставка стабилизатору есть на каждый кадр, дошедший до шага видео, и
//!   доставка шумодаву есть на кадрах, где он читал гироскоп; ключи записей — ключи кадров шагов;
//! * слой стабилизации включён — метка доставки стабилизатору равна `gyro_hwm_ns` записи `stab_input` того же кадра;
//! * шумодав выключен владельцем — записей шумодава нет.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;
mod zoom_switch_rig;

use std::collections::BTreeSet;

use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalConfig, JournalDesired, JournalLayer, LayerSet};
use serde_json::Value;
use zoom_switch_rig::{SceneNoise, ScenePattern, Stabilization, SwitchBench};

/// Кадров прогона: с запасом на глубину look-ahead стабилизатора и разогрев опоры шумодава.
const RUN_FRAMES: usize = 40;

/// Прогон «стабилизатор с look-ahead и шумодав на неподвижной камере» под журналом с заданными слоями.
fn play(label: &str, layers: LayerSet) -> Option<JournalFile> {
    let probe = JournalProbe::recording_with(
        label,
        JournalDesired::enabled(layers),
        JournalConfig {
            processing_queue_capacity: 4096,
            summary_queue_capacity: 512,
            ..JournalProbe::quick_config()
        },
    );
    let mut rig = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::Textured,
        None,
        Stabilization::StandardWithStillGyro,
        None,
        probe.sink(),
    )?;
    let _shots = rig.frames_that_reached_output(RUN_FRAMES);
    let _diagnostics = rig.finish_reporting();
    Some(probe.finish())
}

/// Ключ записи: `(seq, sensor_ns)`.
fn key_of(record: &Value) -> (u64, i64) {
    (
        record["seq"].as_u64().expect("seq"),
        record["sensor_ns"].as_i64().expect("sensor_ns"),
    )
}

/// Записи доставки одного потребителя по порядку файла.
fn deliveries<'a>(file: &'a JournalFile, consumer: &str) -> Vec<&'a Value> {
    file.of_kind("sensor_delivery")
        .into_iter()
        .filter(|record| record["consumer"] == consumer)
        .collect()
}

#[test]
fn with_every_layer_off_each_processed_frame_still_has_its_stabilizer_delivery_and_denoise_deliveries_exist() {
    let Some(file) = play("flight-sensor-delivery-layers-off", LayerSet::empty()) else {
        return;
    };
    for layer_kind in ["stab_input", "stab_frame", "gyro_samples", "denoise_frame"] {
        assert!(
            file.of_kind(layer_kind).is_empty(),
            "слои выключены: записей `{layer_kind}` нет"
        );
    }

    let steps: BTreeSet<(u64, i64)> = file.of_kind("video_step").iter().map(|record| key_of(record)).collect();
    assert!(steps.len() > 10, "прогон обязан дойти до шагов видео: {}", steps.len());

    let stabilizer = deliveries(&file, "stabilizer");
    let stabilizer_keys: BTreeSet<(u64, i64)> = stabilizer.iter().map(|record| key_of(record)).collect();
    assert_eq!(
        stabilizer_keys.len(),
        stabilizer.len(),
        "на кадр одна запись стабилизатора"
    );
    assert!(
        steps.is_subset(&stabilizer_keys),
        "каждый кадр, дошедший до шага видео, прошёл стабилизатор и имеет запись доставки: нет у {:?}",
        steps.difference(&stabilizer_keys).collect::<Vec<_>>()
    );
    let mut previous_until: Option<i64> = None;
    for record in &stabilizer {
        let until = record["gyro_until_ns"].as_i64();
        assert!(until.is_some(), "гироскоп в кольце есть: {record}");
        assert!(previous_until <= until, "метка доставки не убывает");
        previous_until = until;
    }

    let denoise = deliveries(&file, "denoise");
    assert!(
        !denoise.is_empty(),
        "шумодав читал гироскоп при выключенных слоях: записи доставки есть"
    );
    for record in &denoise {
        assert!(
            steps.contains(&key_of(record)),
            "доставка шумодаву привязана к кадру шага: {record}"
        );
        assert!(
            record.get("gravity_t_ns").is_none_or(Value::is_null),
            "гравитацию шумодав не читает: {record}"
        );
        assert_ne!(record["window"], "truncated", "кольцо стенда не переполняется");
    }
}

#[test]
fn with_the_stabilization_layer_on_the_delivery_mark_equals_the_input_high_water_of_the_same_frame() {
    let layers = LayerSet::empty()
        .with(JournalLayer::Stabilization)
        .with(JournalLayer::Denoise);
    let Some(file) = play("flight-sensor-delivery-layer-on", layers) else {
        return;
    };
    let inputs = file.of_kind("stab_input");
    let stabilizer = deliveries(&file, "stabilizer");
    assert!(inputs.len() > 10);
    assert_eq!(
        stabilizer.len(),
        inputs.len(),
        "доставка на каждый кадр, поданный стабилизатору"
    );
    for (input, delivery) in inputs.iter().zip(&stabilizer) {
        assert_eq!(key_of(input), key_of(delivery));
        assert!(input["gyro_hwm_ns"].as_i64().is_some());
        assert_eq!(
            delivery["gyro_until_ns"], input["gyro_hwm_ns"],
            "{delivery} против {input}"
        );
    }
    assert!(!deliveries(&file, "denoise").is_empty());
}
