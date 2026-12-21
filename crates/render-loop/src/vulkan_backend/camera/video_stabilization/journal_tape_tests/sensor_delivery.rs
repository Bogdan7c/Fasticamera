//! Записи-входы `sensor_delivery` стабилизатора (E143): на каждый принятый кадр — до какой метки прочитан гироскоп,
//! какое показание гравитации отдано и цело ли окно. Пишутся при любых слоях журнала (FR108).

use frame_journal::LayerSet;
use serde_json::Value;
use shell_contract::gravity::GravityVector;

use super::super::*;
use super::InjectedRejection;
use super::rig::{DEFAULT_RING_CAPACITY, Outcome, RingFill, Scenario, frame_ts, horizon_config, sequence_of};

/// Записи доставки стабилизатору в файле, по порядку.
fn stabilizer_deliveries(outcome: &Outcome) -> Vec<&Value> {
    outcome
        .file
        .of_kind("sensor_delivery")
        .into_iter()
        .filter(|record| record["consumer"] == "stabilizer")
        .collect()
}

#[test]
fn every_processed_frame_has_a_delivery_with_all_layers_off_and_keys_that_match_the_frames() {
    let mut scenario = Scenario::new(10);
    scenario.layers = LayerSet::empty();
    let outcome = scenario.run();

    // Слои выключены: записей слоя нет вовсе, а вход доставки есть (он живёт в основе).
    assert!(outcome.file.of_kind("stab_input").is_empty());
    let deliveries = stabilizer_deliveries(&outcome);
    assert_eq!(deliveries.len(), 10, "по записи на каждый обработанный кадр");
    let mut previous_until: Option<i64> = None;
    for (index, record) in deliveries.iter().enumerate() {
        assert_eq!(
            record["seq"].as_u64(),
            Some(sequence_of(index)),
            "ключ кадра {index}: seq"
        );
        assert_eq!(
            record["sensor_ns"].as_i64(),
            Some(frame_ts(index)),
            "ключ кадра {index}: sensor_ns"
        );
        let until = record["gyro_until_ns"].as_i64().expect("гироскоп в кольце есть");
        assert!(
            previous_until <= Some(until),
            "метка не убывает: {previous_until:?} -> {until}"
        );
        previous_until = Some(until);
        assert!(
            record.get("gravity_t_ns").is_none_or(Value::is_null),
            "гравитацию стабилизатору в этом сценарии не отдавали"
        );
        assert_ne!(record["window"], "truncated", "кольцо большое: вытеснения нет");
    }
}

#[test]
fn with_the_stabilization_layer_on_the_delivery_end_equals_the_input_high_water_of_the_same_frame() {
    let mut scenario = Scenario::new(12);
    scenario.fill = RingFill::Upfront;
    let outcome = scenario.run();

    let inputs = outcome.file.of_kind("stab_input");
    let deliveries = stabilizer_deliveries(&outcome);
    assert_eq!(inputs.len(), 12);
    assert_eq!(deliveries.len(), inputs.len());
    for (input, delivery) in inputs.iter().zip(&deliveries) {
        assert_eq!(delivery["seq"], input["seq"], "та же запись про тот же кадр");
        assert_eq!(delivery["sensor_ns"], input["sensor_ns"]);
        assert!(input["gyro_hwm_ns"].as_i64().is_some());
        assert_eq!(
            delivery["gyro_until_ns"], input["gyro_hwm_ns"],
            "«до какой метки прочитан» = высокая вода стабилизатора"
        );
    }
}

#[test]
fn the_delivered_gravity_reading_is_named_by_its_own_timestamp() {
    let mut scenario = Scenario::new(6);
    scenario.config = horizon_config();
    scenario.gravity = Some(GravitySample {
        time: BoottimeNanos::from_nanos(777_000),
        vector: GravityVector { x: 0.0, y: 9.8, z: 0.0 },
    });
    scenario.layers = LayerSet::empty();
    let outcome = scenario.run();

    let deliveries = stabilizer_deliveries(&outcome);
    assert_eq!(deliveries.len(), 6);
    for record in deliveries {
        assert_eq!(record["gravity_t_ns"].as_i64(), Some(777_000));
    }
}

#[test]
fn a_ring_that_evicted_the_start_of_the_window_makes_the_delivery_truncated() {
    // Кольцо на 110 отсчётов заполнено заранее до конца сценария (в нём ~116 отсчётов): вытеснены самые ранние, поэтому
    // окна ранних кадров урезаны, а окна поздних целы.
    let mut scenario = Scenario::new(10);
    scenario.fill = RingFill::Upfront;
    scenario.ring_capacity = 110;
    scenario.layers = LayerSet::empty();
    let outcome = scenario.run();

    let deliveries = stabilizer_deliveries(&outcome);
    assert_eq!(deliveries.len(), 10);
    assert_eq!(
        deliveries[0]["window"], "truncated",
        "окно первого кадра вытеснено кольцом"
    );
    assert!(
        deliveries.iter().any(|record| record["window"] != "truncated"),
        "контроль: поздние кадры читают то, что в кольце осталось целиком"
    );

    // Тот же сценарий с большим кольцом ничего не помечает: признак даёт вытеснение, а не форма окна.
    let mut roomy = Scenario::new(10);
    roomy.fill = RingFill::Upfront;
    roomy.ring_capacity = DEFAULT_RING_CAPACITY;
    roomy.layers = LayerSet::empty();
    let roomy = roomy.run();
    assert!(
        stabilizer_deliveries(&roomy)
            .iter()
            .all(|record| record["window"] != "truncated")
    );
}

#[test]
fn a_stabilizer_that_is_off_writes_no_deliveries() {
    let mut scenario = Scenario::new(5);
    scenario.config.mode = StabilizationMode::Off;
    let outcome = scenario.run();
    assert!(
        outcome.file.of_kind("sensor_delivery").is_empty(),
        "стабилизация выключена: потребителя нет, записей нет"
    );
}

#[test]
fn a_frame_rejected_before_the_gyro_read_gets_no_delivery_and_the_rest_keep_theirs() {
    let mut scenario = Scenario::new(6);
    scenario.layers = LayerSet::empty();
    scenario.rejection_at = Some((2, InjectedRejection::NoGeometry));
    let outcome = scenario.run();

    let keys: Vec<u64> = stabilizer_deliveries(&outcome)
        .iter()
        .map(|record| record["seq"].as_u64().unwrap())
        .collect();
    let expected: Vec<u64> = (0..6).filter(|index| *index != 2).map(sequence_of).collect();
    assert_eq!(
        keys, expected,
        "кадр, не дошедший до чтения гироскопа, доставки не получил"
    );
}

#[test]
fn delivery_records_change_nothing_the_stabilizer_decides() {
    let mut with_journal = Scenario::new(10);
    with_journal.layers = LayerSet::empty();
    let with_journal = with_journal.run();
    let mut without_journal = Scenario::new(10);
    without_journal.journal_attached = false;
    let without_journal = without_journal.run();
    assert_eq!(with_journal.grids, without_journal.grids, "в шейдер ушли те же сетки");
    assert_eq!(with_journal.diagnostics, without_journal.diagnostics);
    assert_eq!(with_journal.final_memory, without_journal.final_memory);
}
