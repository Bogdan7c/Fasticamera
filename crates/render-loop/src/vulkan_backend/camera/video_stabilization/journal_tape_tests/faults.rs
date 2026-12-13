//! Дыры гироскопа, кадры без геометрии и времени, сверка со счётчиками диагностики (E21), слой выключен (E10, E13).

use std::time::Duration;

use frame_journal::LayerSet;
use serde_json::{Value, json};

use super::super::*;
use super::InjectedRejection;
use super::rig::{INSTANCE, Outcome, RingFill, Scenario, frame_ts, horizon_config, sequence_of, tilted_gravity};

/// Записи слоя `stabilization` в файле (всех видов).
const LAYER_KINDS: [&str; 6] = [
    "stab_config",
    "stab_input",
    "stab_frame",
    "gyro_samples",
    "stab_control",
    "stab_grid",
];

fn degraded_events(outcome: &Outcome) -> Vec<&Value> {
    outcome.file.events("stabilization_degraded")
}

/// Сценарий с дырой гироскопа 105..165 мс: отсчёты 102,5 и 167,5 мс — края дыры.
fn scenario_with_a_gyro_hole() -> Scenario {
    let mut scenario = Scenario::new(14);
    // Весь гироскоп в кольце заранее: края дыры известны точно (при подаче «по ходу» конец дыры — край окна кадра).
    scenario.fill = RingFill::Upfront;
    scenario.holes = vec![(105_000_000, 165_000_000)];
    scenario
}

#[test]
fn a_gyro_hole_is_visible_in_the_input_then_in_the_degraded_output_and_in_the_base_event_on_the_same_frame() {
    let outcome = scenario_with_a_gyro_hole().run();
    let inputs = outcome.file.of_kind("stab_input");
    let gap_inputs: Vec<&&Value> = inputs
        .iter()
        .filter(|record| record["push"]["coverage"] == "gap")
        .collect();
    assert!(
        gap_inputs.len() >= 2,
        "дыра задела окна нескольких кадров: {}",
        gap_inputs.len()
    );
    assert!(
        inputs.iter().any(|record| record["push"]["coverage"] == "ok"),
        "кадры до дыры покрыты"
    );
    for record in &gap_inputs {
        assert_eq!(
            record["push"]["gap_from_ns"], 102_500_000,
            "последний отсчёт перед дырой"
        );
        assert_eq!(record["push"]["gap_to_ns"], 167_500_000, "первый отсчёт после дыры");
        assert_eq!(
            record["push"]["step_rotation"],
            json!([0.0, 0.0, 0.0]),
            "движение не подделывается"
        );
    }

    let degraded_frames: Vec<&Value> = outcome
        .file
        .of_kind("stab_frame")
        .into_iter()
        .filter(|record| record["outcome"] == "degraded")
        .collect();
    assert!(!degraded_frames.is_empty(), "деградировавшие кадры дошли до выхода");
    let events = degraded_events(&outcome);
    assert_eq!(
        events.len(),
        degraded_frames.len(),
        "по событию основы на каждый такой выходной кадр"
    );
    for record in &degraded_frames {
        assert_eq!(record["reason"], "gap");
        assert_eq!(record["gap_from_ns"], 102_500_000);
        assert_eq!(record["gap_to_ns"], 167_500_000);
        assert_eq!(record["grid_source"], "unsolved");
        // Тот же кадр во входе: покрытие `gap` с теми же границами и тем же ключом.
        let input = inputs
            .iter()
            .find(|input| input["frame_id"] == record["frame_id"])
            .expect("у выхода есть вход");
        assert_eq!(input["push"]["coverage"], "gap");
        assert_eq!(input["seq"], record["seq"]);
        // Событие основы — на ВЫХОДНОМ кадре.
        let event = events
            .iter()
            .find(|event| event["seq"] == record["seq"])
            .expect("событие на этом кадре");
        assert_eq!(event["cause"], "gyro_gap");
        assert_eq!(event["sensor_ns"], record["sensor_ns"]);
    }
}

#[test]
fn an_empty_ring_degrades_frames_as_no_samples() {
    let mut scenario = Scenario::new(10);
    scenario.holes = vec![(0, i64::MAX / 2)];
    let outcome = scenario.run();
    let degraded: Vec<&Value> = outcome
        .file
        .of_kind("stab_frame")
        .into_iter()
        .filter(|record| record["outcome"] == "degraded")
        .collect();
    assert_eq!(degraded.len(), 7, "все выходные кадры без гироскопа деградировали");
    assert!(
        degraded
            .iter()
            .all(|record| record["reason"] == "no_samples" && record.get("gap_from_ns").is_none())
    );
    let events = degraded_events(&outcome);
    assert_eq!(events.len(), 7);
    assert!(events.iter().all(|event| event["cause"] == "gyro_no_samples"));
    assert!(
        outcome
            .file
            .of_kind("stab_input")
            .iter()
            .all(|record| record["push"]["coverage"] == "no_samples" && record["push"]["samples"] == 0)
    );
}

#[test]
fn a_frame_without_geometry_is_recorded_as_an_input_and_as_a_base_event_and_not_handed_to_the_stabilizer() {
    let mut scenario = Scenario::new(8);
    scenario.rejection_at = Some((4, InjectedRejection::NoGeometry));
    let outcome = scenario.run();
    let inputs = outcome.file.of_kind("stab_input");
    assert_eq!(inputs.len(), 8, "кадр без геометрии тоже виден");
    let rejected = inputs[4];
    assert_eq!(rejected["ingest"], "no_geometry");
    assert_eq!(rejected["seq"], sequence_of(4));
    assert_eq!(rejected["sensor_ns"], frame_ts(4));
    assert!(
        rejected.get("geometry").is_none(),
        "геометрии нет — поля нет, а не нули"
    );
    assert!(
        rejected.get("push").is_none(),
        "стабилизатору кадр не подавали — отчёта о подаче нет"
    );
    assert_eq!(
        rejected["timing"]["fallback"], "none",
        "подстановки не было: время из паспорта как есть"
    );
    assert_eq!(
        inputs.iter().filter(|record| record.get("push").is_some()).count(),
        7,
        "отчёт о подаче есть у каждого поданного кадра"
    );
    assert!(
        inputs
            .iter()
            .enumerate()
            .all(|(i, record)| (i == 4) == (record["ingest"] != "pushed"))
    );
    let events = degraded_events(&outcome);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["cause"], "no_geometry");
    assert_eq!(events[0]["seq"], sequence_of(4));
    assert_eq!(outcome.diagnostics.degraded_frames, 1, "счётчик вырос на тот же кадр");
    assert_eq!(
        outcome.file.of_kind("stab_frame").len(),
        4,
        "7 поданных кадров при глубине 3 — 4 выхода"
    );
}

#[test]
fn a_frame_with_bad_timing_keeps_the_timing_resolved_from_the_stream_memory_and_its_geometry() {
    let mut scenario = Scenario::new(8);
    // Паспорта первых кадров: выдержка 4 мс, перекос 10 мс; у кадра 2 паспорт пуст — время подставляет память потока.
    scenario.passport_timing = |index| {
        if index == 2 {
            (None, None)
        } else {
            (Some(Duration::from_millis(4)), Some(Duration::from_millis(10)))
        }
    };
    scenario.rejection_at = Some((2, InjectedRejection::BadTiming));
    let outcome = scenario.run();
    let inputs = outcome.file.of_kind("stab_input");
    let rejected = inputs[2];
    assert_eq!(rejected["ingest"], "bad_timing");
    assert!(
        rejected["geometry"]["focal_px"].as_f64().unwrap() > 100.0,
        "геометрия у кадра есть"
    );
    assert!(
        rejected.get("push").is_none(),
        "до `push_frame` дело не дошло — отчёта нет"
    );
    assert_eq!(
        rejected["timing"]["exposure_ns"], 4_000_000,
        "значение из памяти потока, не умолчание 8 мс"
    );
    assert_eq!(rejected["timing"]["readout_skew_ns"], 10_000_000);
    assert_eq!(
        rejected["timing"]["fallback"], "exposure_and_readout_skew",
        "паспорт значений не принёс"
    );
    assert_eq!(inputs[1]["timing"]["fallback"], "none");
    let events = degraded_events(&outcome);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["cause"], "bad_timing");
    assert_eq!(events[0]["seq"], sequence_of(2));
    assert_eq!(outcome.diagnostics.degraded_frames, 1);
}

#[test]
fn journal_counts_match_the_diagnostic_counters_frame_for_frame() {
    let mut scenario = Scenario::new(16);
    scenario.config = horizon_config();
    scenario.gravity = Some(tilted_gravity());
    scenario.holes = vec![(185_000_000, 245_000_000)];
    let outcome = scenario.run();

    let health = outcome.diagnostics.health;
    assert!(
        outcome.diagnostics.degraded_frames > 0,
        "контроль: сценарий деградирует кадры"
    );
    assert!(
        health.frames_at_bounds_limit() > 0,
        "контроль: сценарий упирает сетку в предел"
    );
    assert!(
        health.frames_at_horizon_limit() > 0,
        "контроль: сценарий упирает выравнивание горизонта"
    );

    let frames = outcome.file.of_kind("stab_frame");
    assert_eq!(
        degraded_events(&outcome).len() as u64,
        outcome.diagnostics.degraded_frames,
        "событий `stabilization_degraded` столько же, на сколько вырос `degraded_frames`"
    );
    assert_eq!(
        frames
            .iter()
            .filter(|record| record["grid_boundary_flag"] == true)
            .count() as u64,
        health.frames_at_bounds_limit(),
        "кадров с признаком упора сетки столько же, на сколько вырос `frames_at_bounds_limit`"
    );
    assert_eq!(
        frames
            .iter()
            .filter(|record| record["horizon"]["at_limit"] == true)
            .count() as u64,
        health.frames_at_horizon_limit(),
        "кадров с пределом горизонта столько же, на сколько вырос `frames_at_horizon_limit`"
    );
    let at_limit: Vec<&&Value> = frames
        .iter()
        .filter(|record| record["horizon"]["at_limit"] == true)
        .collect();
    assert!(
        at_limit
            .iter()
            .all(|record| record["horizon"]["residual_roll_rad"].is_number()),
        "у кадра на пределе горизонта записан остаточный завал"
    );
    assert!(frames.iter().all(|record| record["instance"] == INSTANCE));
}

/// Сценарий для сравнения «со слоем / без слоя / без журнала»: деградации, упоры и предел горизонта — всё есть.
fn comparison_scenario() -> Scenario {
    let mut scenario = Scenario::new(16);
    scenario.config = horizon_config();
    scenario.gravity = Some(tilted_gravity());
    scenario.holes = vec![(185_000_000, 245_000_000)];
    scenario
}

#[test]
fn a_disabled_layer_writes_no_layer_records_but_keeps_the_base_event_and_changes_no_behavior() {
    let with_layer = comparison_scenario().run();

    let mut layer_off = comparison_scenario();
    layer_off.layers = LayerSet::empty();
    let layer_off = layer_off.run();

    let mut no_journal = comparison_scenario();
    no_journal.journal_attached = false;
    let no_journal = no_journal.run();

    for kind in LAYER_KINDS {
        assert!(
            layer_off.file.of_kind(kind).is_empty(),
            "слой выключен — записей `{kind}` нет"
        );
        assert!(
            no_journal.file.of_kind(kind).is_empty(),
            "журнал не подключён — записей `{kind}` нет"
        );
    }
    assert!(
        !with_layer.file.of_kind("stab_input").is_empty(),
        "контроль: со слоем записи есть"
    );

    // Событие основы остаётся без слоя и несёт ключ выходного кадра.
    let events = degraded_events(&layer_off);
    assert_eq!(events.len() as u64, layer_off.diagnostics.degraded_frames);
    assert!(!events.is_empty());
    assert!(
        events
            .iter()
            .all(|event| event["seq"].is_u64()
                && matches!(event["cause"].as_str(), Some("gyro_gap" | "gyro_no_samples"))),
        "событие без слоя несёт ключ выходного кадра и причину гироскопа"
    );
    assert!(
        degraded_events(&no_journal).is_empty(),
        "стабилизатор без журнала не пишет и событий"
    );

    // Поведение стабилизатора и все счётчики не зависят от журнала и слоя.
    assert_eq!(with_layer.diagnostics, layer_off.diagnostics);
    assert_eq!(with_layer.diagnostics, no_journal.diagnostics);
    assert_eq!(with_layer.grids, layer_off.grids, "в шейдер ушли те же сетки");
    assert_eq!(with_layer.grids, no_journal.grids);
    assert_eq!(
        with_layer.final_memory, no_journal.final_memory,
        "и память стабилизатора та же"
    );
}

#[test]
fn the_layer_gate_keeps_the_tape_idle_when_the_layer_is_off() {
    use crate::vulkan_backend::camera::journal::stabilization::{SharedGyroCursor, StabilizerInstance};
    use crate::vulkan_backend::camera::journal::test_probe::JournalProbe;
    let mut scenario = Scenario::new(0);
    scenario.layers = LayerSet::empty();
    let probe = JournalProbe::recording_with("tape-idle", scenario.desired(), JournalProbe::quick_config());
    let mut tape = StabilizerJournalTape::attached(
        probe.sink(),
        StabilizerInstance::numbered(1),
        SharedGyroCursor::default(),
        frame_journal::record::StabMode::Action,
        4,
    );
    tape.begin_frame();
    // Слой выключен: ни вход, ни выход собираться не должны — замыкания не вызываются вовсе.
    tape.note_input(|| panic!("запись входа собрана при выключенном слое"));
    tape.note_output(|| panic!("запись выхода собрана при выключенном слое"));
    // Основа идёт, поэтому ключи кадров помнятся (для событий основы).
    tape.remember_frame(1, FrameKey { seq: 9, sensor_ns: 99 });
    assert_eq!(tape.recall_frame(1), Some(FrameKey { seq: 9, sensor_ns: 99 }));
    drop(probe);

    // Журнал выключен целиком: ключи не копятся.
    let mut idle = StabilizerJournalTape::attached(
        frame_journal::JournalSink::disabled(),
        StabilizerInstance::numbered(1),
        SharedGyroCursor::default(),
        frame_journal::record::StabMode::Action,
        4,
    );
    idle.begin_frame();
    idle.remember_frame(1, FrameKey { seq: 9, sensor_ns: 99 });
    assert_eq!(idle.recall_frame(1), None, "журнал выключен — таблица ключей не растёт");
}
