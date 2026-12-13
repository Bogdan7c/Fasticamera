//! Сверка с прежними счётчиками и плитки замера: что инструмент печатает, то и сходится с известными числами.

use serde_json::Value;

use super::stand::{self, ChainSetup, ChainStand, PipelineDelay};
use super::{TAP_X, TAP_Y, ae_rig, tool, tool_available, warmed_up};

/// Сверка счётчиков старой диагностики с журналом: раздел `three_a` по снимкам стенда → `summary --three-a`.
pub fn reconciliation_of(
    run: &stand::ChainRun,
    before: &stand::CountersSnapshot,
    at_stop: &stand::CountersSnapshot,
) -> Value {
    let section = stand::three_a_section(before, at_stop);
    let section_file = run.write_next_to(stand::THREE_A_SECTION_SUFFIX, &section);
    let summary = tool::summary_with_three_a(run.path(), &section_file).json();
    summary["three_a"]["reconciliation"].clone()
}

/// Запись сверки об одном счётчике.
pub fn counter_entry<'a>(reconciliation: &'a Value, name: &str) -> &'a Value {
    reconciliation["counters"]
        .as_array()
        .expect("счётчики сверки")
        .iter()
        .find(|entry| entry["counter"] == name)
        .unwrap_or_else(|| panic!("счётчика {name} нет в сверке"))
}

/// Каждый сверенный счётчик назван в ответе с вердиктом `ok`; возвращает число сверенных.
pub fn assert_every_compared_counter_is_ok(reconciliation: &Value) -> usize {
    assert_eq!(reconciliation["verdict"], "ok", "сверка: {reconciliation}");
    let counters = reconciliation["counters"].as_array().expect("счётчики сверки");
    let mut compared = 0;
    for entry in counters {
        if entry["verdict"] == "not_compared" {
            eprintln!("  не сверен: {} — {}", entry["counter"], entry["reason"]);
            continue;
        }
        assert_eq!(entry["verdict"], "ok", "счётчик {entry}");
        compared += 1;
    }
    compared
}

#[test]
fn the_old_counters_and_the_journal_agree_on_a_clean_run_and_the_tool_notices_a_tampered_counter() {
    if !tool_available() {
        return;
    }
    let mut setup = ChainSetup::new("chain-reconcile", PipelineDelay::frames(4));
    // Замер раз в три кадра: счётчики расписания (`requested`/`skipped_by_period`) не нули оба.
    setup.statistics_every_n_frames = 3;
    let Some(mut stand) = warmed_up(setup) else {
        return;
    };
    let before = stand.counters_snapshot();
    stand.tap(TAP_X, TAP_Y);
    stand.wait_point_held();
    stand.run(20);
    stand.rig.light *= 4.0;
    stand.run(70);
    let at_stop = stand.counters_snapshot();
    let run = stand.finish();
    assert_eq!(run.file.records_lost, 0);

    eprintln!(
        "счётчики AE за окно: {}",
        stand::three_a_section(&before, &at_stop)["delta_until_stop"]
    );
    let reconciliation = reconciliation_of(&run, &before, &at_stop);
    let compared = assert_every_compared_counter_is_ok(&reconciliation);
    eprintln!(
        "сверено счётчиков: {compared}, не сверяются: {}",
        reconciliation["not_mirrored"]
    );
    assert!(compared >= 14, "сверено мало счётчиков: {compared}");
    // Сверка не пустая: главные счётчики в окне ненулевые и сошлись с журналом число в число.
    for (name, at_least) in [
        ("accepted", 20),
        ("proposals_published", 5),
        ("requested", 20),
        ("skipped_by_period", 20),
        ("points_released", 1),
    ] {
        let entry = counter_entry(&reconciliation, name);
        eprintln!("  {name}: отчёт {}, журнал {}", entry["report"], entry["journal"]);
        assert!(entry["report"].as_u64().expect("отчёт") >= at_least, "{entry}");
        assert_eq!(entry["report"], entry["journal"], "{entry}");
    }

    // Контроль: подправленный счётчик приводит к вердикту `mismatch` (иначе сверка ничего не доказывала бы).
    let mut tampered = at_stop.clone();
    tampered.auto_exposure["accepted"] =
        serde_json::json!(tampered.auto_exposure["accepted"].as_u64().expect("число") + 1);
    let reconciliation = reconciliation_of(&run, &before, &tampered);
    assert_eq!(reconciliation["verdict"], "mismatch", "{reconciliation}");
    let broken: Vec<&Value> = reconciliation["counters"]
        .as_array()
        .expect("счётчики")
        .iter()
        .filter(|e| e["verdict"] == "mismatch")
        .collect();
    assert_eq!(broken.len(), 1, "{broken:?}");
    assert_eq!(broken[0]["counter"], "accepted");
}

#[test]
fn the_tool_zones_of_the_ae_tiles_equal_the_cpu_reference_of_the_known_scene() {
    if !tool_available() {
        return;
    }
    let mut setup = ChainSetup::new("chain-tiles", PipelineDelay::frames(4));
    setup.layout = ae_rig::cpu_reference::varied_layout();
    let Some(mut stand) = ChainStand::start(setup) else {
        return;
    };
    stand.resume();
    // Эталон строится по тем же числам стенда: сцена известна, экспозиция кадра — та, что стояла на нём. Свет меняется
    // посреди прогона, поэтому эталон кадра берётся сразу после него, пока свет стенда тот же.
    let reference_of_last_frame = |stand: &ChainStand| {
        let frame = usize::try_from(stand.rig.frame).expect("кадр") - 1;
        (
            frame,
            ae_rig::cpu_reference::cpu_reference(&stand.rig.scene_tiles(stand.applied_product_of_frame(frame))),
        )
    };
    stand.run(13);
    let dim_scene_frame = reference_of_last_frame(&stand);
    stand.rig.light *= 0.5; // свет вдвое слабее: плитки сцены и экспозиция AE другие
    stand.run(12);
    let dimmer_scene_frame = reference_of_last_frame(&stand);
    // Плитки кадра дописываются через 1–3 кадра после отправки: даём конвейеру дойти до плиток проверяемого кадра.
    stand.run(4);
    let (checked_frames, references): (Vec<usize>, Vec<_>) = [dim_scene_frame, dimmer_scene_frame].into_iter().unzip();
    let run = stand.finish();
    for (frame, reference) in checked_frames.iter().zip(&references) {
        let sensor_ns = stand::sensor_ns_of_frame(i64::try_from(*frame).expect("кадр"));
        let seq = run
            .file
            .of_kind("shader_summary")
            .into_iter()
            .find(|record| record["stage"] == "ae_tiles" && record["sensor_ns"].as_i64() == Some(sensor_ns))
            .and_then(|record| record["seq"].as_u64())
            .unwrap_or_else(|| panic!("у кадра {frame} нет плиток"));
        let answer = tool::zones_of_seq(run.path(), "ae_tiles", "sum_g", seq);
        if *frame == checked_frames[0] {
            answer.print("zones ae_tiles sum_g");
        }
        let json = answer.json();
        let zones = json_zones(&json);
        assert_eq!(
            zones.len(),
            reference.tiles().len(),
            "зон столько же, сколько плиток сетки 32×24"
        );
        let mut worst = 0_u64;
        for (zone, tile) in reference.tiles().iter().enumerate() {
            let difference = zones[zone].abs_diff(u64::from(tile.sum_g));
            worst = worst.max(difference);
            // Деление уровня на видеокарте не точное: сумма плитки может разойтись на один шаг квантования.
            assert!(
                difference <= 1,
                "кадр {frame}, зона {zone}: инструмент {}, эталон {}",
                zones[zone],
                tile.sum_g
            );
        }
        eprintln!(
            "кадр {frame} (seq {seq}): {} зон, наибольшее расхождение с эталоном CPU {worst}",
            zones.len()
        );
    }
    // Контроль: у двух кадров с разной экспозицией плитки разные (иначе сверка по зонам ничего не доказывала бы).
    assert_ne!(references[0].tiles()[0].sum_g, references[1].tiles()[0].sum_g);
}

/// Значения зон из ответа `zones --json` по номеру зоны (сетка 32×24: номер = столбец + 32 × строка).
fn json_zones(answer: &Value) -> Vec<u64> {
    let zones = answer["zones"].as_array().expect("зоны");
    let mut values = vec![0_u64; zones.len()];
    for zone in zones {
        let (column, row) = (
            zone["column"].as_u64().expect("столбец"),
            zone["row"].as_u64().expect("строка"),
        );
        let index = usize::try_from(column + 32 * row).expect("номер зоны");
        assert_eq!(
            zone["zone"].as_u64(),
            u64::try_from(index).ok(),
            "нумерация зон построчная: {zone}"
        );
        assert_eq!(zone["value_kind"], "raw");
        values[index] = zone["raw"].as_u64().expect("сумма зоны");
    }
    values
}
