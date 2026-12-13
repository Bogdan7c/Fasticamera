//! Набор стадий ISP и отпечаток вида в записи `processing_params` «чёрного ящика» (flight-recorder 04, пакет F2) на
//! настоящем `VulkanDisplayBackend` (RADV, headless).
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * запись несёт ПРИМЕНЁННЫЙ набор стадий ISP (в порядке прохода) и отпечаток вида: тот же, что у рецепта, собранного
//!   тестом независимо (`LookRecipe::fingerprint`);
//! * видоискатель без цепочки: смена набора (`SetIspStages`) даёт запись с одним `changed = [stages]` на ПЕРВОМ кадре с
//!   новым набором, параметры при этом не пересчитываются (счётчик `params_resolved` её не включает);
//! * видеоцепочка — фиксированный продуктовый проход: настроенный набор на неё не действует (записи нет), а отключённая
//!   статистика AWB переднего прохода — действует (запись есть);
//! * смена вида даёт `changed` с `look` и новый отпечаток рецепта.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod flight_summary_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;

use flight_journal_rig::{JournalFile, JournalProbe};
use flight_summary_rig::{Geometry, Scene, SummaryStand, bench_config};
use frame_journal::{JournalConfig, JournalDesired, JournalLayer, LayerSet};
use isp_vulkan::viewfinder::{IspStage, IspStageSet};
use look_contract::{LookKnob, LookRecipe, LookSettings, ToneBaseModel};
use render_loop::backend::DisplayBackend as _;
use render_loop::viewfinder::{ViewfinderCommand, ViewfinderCommandOutcome};
use serde_json::Value;
use viewfinder_rig::MANUAL_KELVIN;
use vulkan_support::held_white;

fn probe_with_processing(label: &str) -> JournalProbe {
    JournalProbe::recording_with(
        label,
        JournalDesired::enabled(LayerSet::empty().with(JournalLayer::ProcessingZoom)),
        JournalConfig {
            processing_queue_capacity: 4096,
            ..JournalProbe::quick_config()
        },
    )
}

fn mid_grey() -> viewfinder_rig::CellValues {
    viewfinder_rig::CellValues {
        red: 300,
        green: 300,
        blue: 300,
    }
}

fn seq_of(record: &Value) -> u64 {
    record["seq"].as_u64().expect("seq")
}

fn changed_of(record: &Value) -> Vec<&str> {
    record["changed"]
        .as_array()
        .expect("changed — массив")
        .iter()
        .map(|name| name.as_str().expect("имя входа"))
        .collect()
}

/// Стенд с видеоцепочкой: белая удержана, сцена ровная.
fn chain_stand(probe: &JournalProbe) -> Option<SummaryStand> {
    SummaryStand::start_with_white(
        probe.sink(),
        vec![Scene::flat(mid_grey())],
        |_| 0,
        Geometry::DEFAULT,
        bench_config(),
        held_white(MANUAL_KELVIN),
    )
}

/// Имена стадий продуктового набора на стенде: все, кроме виньетирования и таблицы вида.
fn product_stage_names() -> Value {
    serde_json::json!([
        "levels",
        "white_balance",
        "demosaic",
        "color",
        "gamut_compression",
        "tone",
        "look_color",
        "output_gamut_compression",
        "oetf",
        "awb_statistics"
    ])
}

fn warm_look() -> LookSettings {
    LookSettings {
        warmth: LookKnob::new(0.5).expect("ручка в диапазоне"),
        ..LookSettings::NEUTRAL
    }
}

/// Записи `processing_params` с причиной `resolved`: пересчёт параметров (а не смена набора стадий и не повтор).
fn resolves_of(file: &JournalFile) -> Vec<&Value> {
    file.of_kind("processing_params")
        .into_iter()
        .filter(|record| record["cause"] == "resolved")
        .collect()
}

// ---- набор стадий ISP и отпечаток вида (пакет F2) ----

/// Видоискатель без видеоцепочки считает с настроенным набором: смена набора посреди прогона даёт запись
/// `processing_params` с одним `stages` на ПЕРВОМ кадре с новым набором, хотя параметры не пересчитывались.
#[test]
fn a_stage_set_change_in_the_plain_viewfinder_gives_a_stages_only_record_on_the_first_frame_with_the_new_set() {
    const BEFORE: usize = 5;
    let probe = probe_with_processing("flight-processing-stages-viewfinder");
    let Some(mut bench) =
        viewfinder_rig::ViewfinderBench::start_with_journal(&bench_config(), mid_grey(), 4 * BEFORE, probe.sink())
    else {
        return;
    };
    for _ in 0..BEFORE {
        bench.show_next_frame();
    }
    let without_tone = IspStageSet::ALL.without(IspStage::Tone);
    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetIspStages(without_tone)),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..BEFORE {
        bench.show_next_frame();
    }
    // Возврат к продукту и повтор того же набора: возврат — запись, повтор — нет.
    assert_eq!(
        bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetIspStages(IspStageSet::ALL)),
        ViewfinderCommandOutcome::Applied
    );
    for _ in 0..BEFORE {
        bench.show_next_frame();
    }
    let params_resolved = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("vf")
        .counters
        .params_resolved;
    bench.finish();
    let file = probe.finish();

    let records = file.of_kind("processing_params");
    assert_eq!(
        records.len(),
        3,
        "первый кадр потока, смена набора, возврат набора: {records:?}"
    );
    assert_eq!(changed_of(records[0]), vec!["stream"]);
    let first_set = records[0]["stages"].clone();
    assert!(
        first_set.as_array().expect("набор").iter().any(|name| name == "tone"),
        "до смены тон-кривая в наборе: {first_set}"
    );
    // Смена набора: причина `stages_changed`, ровно `stages`, набор — прежний без тона, значения параметров те же; запись на первом кадре с новым
    // набором (шестой кадр прогона: номера кадров журнала идут с нуля, команда после пяти кадров).
    assert_eq!(records[0]["cause"], "resolved");
    assert_eq!(records[1]["cause"], "stages_changed", "{}", records[1]);
    assert_eq!(changed_of(records[1]), vec!["stages"], "{}", records[1]);
    let expected_without_tone = Value::Array(
        first_set
            .as_array()
            .expect("набор")
            .iter()
            .filter(|name| *name != "tone")
            .cloned()
            .collect(),
    );
    assert_eq!(records[1]["stages"], expected_without_tone, "{}", records[1]);
    assert_eq!(seq_of(records[1]), BEFORE as u64, "{}", records[1]);
    for field in ["white_xy", "wb_gains", "tone_base", "look_fingerprint"] {
        assert_eq!(records[1][field], records[0][field], "значение {field} не менялось");
    }
    // Возврат набора.
    assert_eq!(changed_of(records[2]), vec!["stages"]);
    assert_eq!(records[2]["stages"], first_set);
    assert_eq!(seq_of(records[2]), 2 * BEFORE as u64);
    // Смена набора — не пересчёт параметров: счётчик пересчётов равен записям без одного `stages`.
    assert_eq!(resolves_of(&file).len() as u64, params_resolved, "{records:?}");
}

/// Видеоцепочка — фиксированный продуктовый проход: настроенный набор на неё не действует (кроме статистики AWB
/// переднего прохода), и журнал называет ПРИМЕНЁННЫЙ набор, а не настроенный.
#[test]
fn the_video_chain_names_the_applied_set_not_the_configured_one() {
    let probe = probe_with_processing("flight-processing-stages-chain");
    let Some(mut stand) = chain_stand(&probe) else {
        return;
    };
    stand.deliver_frames(6);
    // Без тона: цепочка тон всё равно считает — набор в записях не меняется, записи нет.
    let without_tone = IspStageSet::ALL.without(IspStage::Tone);
    assert_eq!(
        stand
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetIspStages(without_tone)),
        ViewfinderCommandOutcome::Applied
    );
    stand.deliver_frames(6);
    // Без статистики AWB: передний проход цепочки её не считает — набор применён другой, запись есть.
    let without_awb = IspStageSet::ALL.without(IspStage::AwbStatistics);
    assert_eq!(
        stand
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetIspStages(without_awb)),
        ViewfinderCommandOutcome::Applied
    );
    stand.deliver_frames(6);
    stand.wake_until_idle();
    stand.finish();
    let file = probe.finish();

    let records = file.of_kind("processing_params");
    assert_eq!(
        records.len(),
        2,
        "первый кадр потока и смена статистики AWB: {records:?}"
    );
    assert_eq!(records[0]["stages"], product_stage_names());
    assert_eq!(changed_of(records[1]), vec!["stages"], "{}", records[1]);
    let mut without_statistics = product_stage_names().as_array().expect("набор").clone();
    without_statistics.retain(|name| name != "awb_statistics");
    assert_eq!(records[1]["stages"], Value::Array(without_statistics));
    let steps = file.of_kind("video_step");
    assert!(
        seq_of(records[1]) >= seq_of(steps[12]) && seq_of(records[1]) <= seq_of(steps[14]),
        "запись смены набора на кадре, обработанном с новым набором (команда перед кадром 12): {} против {}",
        seq_of(records[1]),
        seq_of(steps[12])
    );
}

/// Смена вида: запись называет `look` и новый отпечаток рецепта; значения параметров вида пересчитаны, набор стадий нет.
#[test]
fn a_look_change_names_look_and_carries_the_fingerprint_of_the_new_recipe() {
    let probe = probe_with_processing("flight-processing-look");
    let Some(mut stand) = chain_stand(&probe) else {
        return;
    };
    stand.deliver_frames(6);
    assert_eq!(
        stand
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetLook(Arc::new(warm_look()))),
        ViewfinderCommandOutcome::Applied
    );
    stand.deliver_frames(6);
    stand.wake_until_idle();
    stand.finish();
    let file = probe.finish();

    let records = file.of_kind("processing_params");
    assert_eq!(records.len(), 2, "{records:?}");
    assert!(changed_of(records[1]).contains(&"look"), "{}", records[1]);
    assert!(!changed_of(records[1]).contains(&"stages"), "набор стадий не менялся");
    let fingerprint_of = |settings: LookSettings| {
        LookRecipe {
            base: ToneBaseModel::Agx,
            settings,
        }
        .fingerprint_hex()
    };
    assert_eq!(
        records[0]["look_fingerprint"],
        fingerprint_of(LookSettings::NEUTRAL).as_str()
    );
    assert_eq!(records[1]["look_fingerprint"], fingerprint_of(warm_look()).as_str());
    assert_eq!(records[1]["stages"], records[0]["stages"]);
}

/// Видеоцепочка: каждая запись называет продуктовый набор стадий и отпечаток вида в силе; смена основы тона (часть
/// рецепта вида) меняет отпечаток, набор стадий остаётся.
#[test]
fn every_params_record_of_the_video_chain_carries_the_product_stage_set_and_the_fingerprint_of_the_recipe_in_effect() {
    let probe = probe_with_processing("flight-processing-fingerprint");
    let Some(mut stand) = chain_stand(&probe) else {
        return;
    };
    stand.deliver_frames(6);
    assert_eq!(
        stand
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetToneBase(ToneBaseModel::Aces)),
        ViewfinderCommandOutcome::Applied
    );
    stand.deliver_frames(6);
    stand.wake_until_idle();
    stand.finish();
    let file = probe.finish();

    let records = file.of_kind("processing_params");
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(changed_of(records[1]), vec!["tone_base"]);
    for record in &records {
        // Набор стадий цепочки: продуктовый, без виньетирования (паспорт стенда не откалиброван) и без таблицы вида.
        assert_eq!(record["stages"], product_stage_names(), "{record}");
    }
    let fingerprint = |base: ToneBaseModel| {
        LookRecipe {
            base,
            settings: LookSettings::NEUTRAL,
        }
        .fingerprint_hex()
    };
    assert_eq!(records[0]["look_fingerprint"], fingerprint(ToneBaseModel::Agx).as_str());
    assert_eq!(
        records[1]["look_fingerprint"],
        fingerprint(ToneBaseModel::Aces).as_str()
    );
}
