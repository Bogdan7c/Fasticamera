//! Слой `white` потока рендера в «чёрном ящике» на настоящем драйвере (RADV, полная validation; flight-recorder 05):
//! запись `white_frame` на каждый кадр обработки. Роль владельца белого играет тест: публикует указания в
//! `WhiteLinks::directives`.
//!
//! Что доказывается:
//! * запись есть у каждого кадра обработки, её `applied_xy` — ровно та цветность, что ушла в параметры ISP этого кадра
//!   (бит в бит с `processing_params.white_xy`, E21);
//! * смена белой с плавным переходом видна покадрово: поколение указания растёт, доля перехода растёт, применённое идёт
//!   от старой цели к новой монотонно и кончается ровно на цели;
//! * слой выключен — записей `white_frame` нет, остальные слои пишутся.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod ae_rig;
mod awb_support;
mod flight_journal_rig;
mod support;
mod vulkan_support;
mod white_engine;

use std::time::Duration;

use ae_rig::{DARK_START_PRODUCT, FIRST_TS, FRAME_NANOS, RigSetup, RigStream, SCENE_SCALE, SceneLayout, rig_journaled};
use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
use camera_contract::white::{WhiteDirective, WhiteTransition};
use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalLayer, LayerSet};
use render_loop::config::AutoExposureConfig;
use render_loop::viewfinder::WhiteLinks;
use serde_json::Value;
use vulkan_support::held_white;

fn directive(kelvin: f64, transition: WhiteTransition) -> WhiteDirective {
    WhiteDirective {
        white: WhiteBalanceSetting {
            temperature: ColorTemperature::from_kelvin(kelvin).expect("температура"),
            tint: Tint::NEUTRAL,
        },
        transition,
        request: None,
        from_answer: None,
    }
}

fn mired(record: &Value, field: &str) -> f64 {
    record[field]["mired"]
        .as_f64()
        .unwrap_or_else(|| panic!("нет {field}.mired в {record}"))
}

fn frame_of(record: &Value) -> i64 {
    (JournalFile::int(record, "sensor_ns") - FIRST_TS) / FRAME_NANOS
}

fn white_rig(
    label: &str,
    layers: LayerSet,
    links: WhiteLinks,
) -> Option<(ae_rig::AeRig, std::sync::Arc<support::Journal>, JournalProbe)> {
    let probe = JournalProbe::recording_with_layers(label, layers, 8);
    let (rig, journal) = rig_journaled(
        RigSetup {
            auto_exposure: Some(AutoExposureConfig::default()),
            white_balance: Some(links),
            scene: "checker_bb2800",
            start_product: DARK_START_PRODUCT,
            scene_scale: SCENE_SCALE,
            allow_clipping: false,
            layout: SceneLayout::Uniform,
            stream: RigStream::Reference,
        },
        probe.sink(),
    )?;
    Some((rig, journal, probe))
}

#[test]
fn a_smooth_white_change_is_visible_frame_by_frame_and_the_applied_white_is_what_went_to_the_isp() {
    let links = held_white(2800.0);
    let layers = LayerSet::empty()
        .with(JournalLayer::White)
        .with(JournalLayer::ProcessingZoom);
    let Some((mut rig, journal, probe)) = white_rig("white-ramp", layers, links.clone()) else {
        return;
    };
    rig.run(12);
    let change_frame = rig.frame;
    links
        .directives
        .publish(directive(6500.0, WhiteTransition::Over(Duration::from_millis(300))));
    rig.run(40);
    rig.finish(&journal);
    let file = probe.finish();
    assert_eq!(file.records_lost, 0);

    let frames = file.of_kind("white_frame");
    assert!(frames.len() >= 50, "запись на каждый кадр обработки: {}", frames.len());
    // До смены: поколение 1, перехода нет, применённое — 2800 К.
    for record in frames.iter().filter(|record| frame_of(record) < change_frame) {
        assert_eq!(record["directive_generation"], 1);
        assert_eq!(record["transition"]["state"], "none");
        assert_eq!(record["applied_from"], "directive");
        assert!((mired(record, "applied") - 1.0e6 / 2800.0).abs() < 1e-6);
    }
    // После: поколение 2, переход идёт (доля растёт), применённое монотонно едет к цели и кончает ровно на ней.
    let after: Vec<&&Value> = frames
        .iter()
        .filter(|record| frame_of(record) >= change_frame)
        .collect();
    assert!(after.iter().all(|record| record["directive_generation"] == 2));
    let ramp: Vec<f64> = after
        .iter()
        .filter(|record| record["transition"]["state"] == "ramping")
        .map(|record| record["transition"]["progress"].as_f64().expect("доля"))
        .collect();
    assert!(
        ramp.len() >= 10,
        "300 мс — не меньше десятка кадров перехода: {}",
        ramp.len()
    );
    assert!(
        ramp.windows(2).all(|pair| pair[1] > pair[0]),
        "доля перехода растёт: {ramp:?}"
    );
    let applied: Vec<f64> = after.iter().map(|record| mired(record, "applied")).collect();
    assert!(
        applied.windows(2).all(|pair| pair[1] <= pair[0] + 1e-9),
        "майреды только убывают: {applied:?}"
    );
    let last = after.last().expect("кадры после смены");
    assert_eq!(last["transition"]["state"], "none", "переход закончен");
    assert_eq!(mired(last, "applied"), mired(last, "target"), "кончили ровно на цели");
    assert!((mired(last, "target") - 1.0e6 / 6500.0).abs() < 1e-6);

    // E21: `applied_xy` — то же число, что ушло в параметры ISP (там оно `f32`): сверка по кадрам с записью параметров.
    let params = file.of_kind("processing_params");
    let mut joined = 0;
    for record in &frames {
        let Some(processing) = params.iter().find(|params| params["seq"] == record["seq"]) else {
            continue;
        };
        for (axis, index) in [("x", 0), ("y", 1)] {
            let in_white_frame = record["applied_xy"][axis].as_f64().expect("координата") as f32;
            let in_params = processing["white_xy"][index].as_f64().expect("координата") as f32;
            assert_eq!(in_white_frame, in_params, "кадр {}: {axis}", record["seq"]);
        }
        joined += 1;
    }
    assert!(joined >= 15, "сверено кадров: {joined}");
}

#[test]
fn without_the_white_layer_no_white_frame_is_written_and_the_processing_layer_still_is() {
    let layers = LayerSet::empty().with(JournalLayer::ProcessingZoom);
    let Some((mut rig, journal, probe)) = white_rig("white-off", layers, held_white(2800.0)) else {
        return;
    };
    rig.run(10);
    rig.finish(&journal);
    let file = probe.finish();
    assert!(file.of_kind("white_frame").is_empty());
    assert!(!file.of_kind("processing_params").is_empty(), "соседний слой пишет");
}
