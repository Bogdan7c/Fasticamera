//! Действия человека в журнале: тап, долгий тап (область замера и блокировка) и ручное белое.

use serde_json::Value;

use super::stand::{self, ChainSetup, PipelineDelay};
use super::{TAP_X, TAP_Y, awb_support, tool, tool_available, warmed_up};

#[test]
fn a_tap_becomes_the_base_action_and_the_metering_area_of_the_next_frames_and_a_long_tap_locks() {
    if !tool_available() {
        return;
    }
    let Some(mut stand) = warmed_up(ChainSetup::new("chain-tap", PipelineDelay::frames(4))) else {
        return;
    };
    stand.tap(TAP_X, TAP_Y);
    stand.wait_point_held();
    stand.run(40);
    stand.long_tap(TAP_X, TAP_Y);
    stand.run(40);
    let run = stand.finish();
    assert_eq!(run.file.records_lost, 0);

    let actions = run.file.actions("metering_point");
    assert_eq!(actions.len(), 2, "тап и долгий тап: два действия");
    let (tap, long_tap) = (actions[0], actions[1]);
    assert_eq!(tap["lock"], "unlocked");
    assert_eq!(long_tap["lock"], "locked");
    let rect = |action: &Value| -> Vec<f64> {
        action["rect"]
            .as_array()
            .expect("прямоугольник")
            .iter()
            .map(|v| v.as_f64().expect("доля"))
            .collect()
    };
    // Прямоугольник замера центрирован на точке тапа (в долях кадра).
    for action in [tap, long_tap] {
        let r = rect(action);
        assert!((r[0] + r[2] / 2.0 - f64::from(TAP_X)).abs() < 0.02, "центр по x: {r:?}");
        assert!((r[1] + r[3] / 2.0 - f64::from(TAP_Y)).abs() < 0.02, "центр по y: {r:?}");
    }
    let (tap_request, long_request) = (
        tap["request"].as_u64().expect("номер тапа"),
        long_tap["request"].as_u64().expect("номер"),
    );
    assert_ne!(tap_request, long_request, "у каждого тапа свой номер");

    let frames = run.file.of_kind("ae_frame");
    let first_frame_t = |record: &&Value| record["t"].as_i64().expect("t");
    let tap_t = tap["t"].as_i64().expect("t");
    let long_t = long_tap["t"].as_i64().expect("t");
    let area_request =
        |record: &Value| record["area"]["kind"] == "point" && record["area"]["request"].as_u64() == Some(tap_request);
    // До тапа замер по всему кадру; после — по точке с номером тапа.
    assert!(
        frames
            .iter()
            .filter(|r| first_frame_t(r) < tap_t)
            .all(|r| r["area"]["kind"] == "whole_frame")
    );
    let pointed_after_tap = frames
        .iter()
        .filter(|r| first_frame_t(r) > tap_t && first_frame_t(r) < long_t)
        .filter(|r| area_request(r))
        .count();
    eprintln!("кадров автоматики с областью «точка тапа»: {pointed_after_tap}");
    assert!(
        pointed_after_tap >= 20,
        "после тапа область замера — точка: {pointed_after_tap}"
    );
    assert!(
        frames
            .iter()
            .filter(|r| first_frame_t(r) > tap_t && first_frame_t(r) < long_t)
            .filter(|r| area_request(r))
            .all(|r| r["lock"] == "unlocked")
    );
    // Долгий тап: блокировка на кадрах после него.
    let locked_after = frames
        .iter()
        .filter(|r| {
            first_frame_t(r) > long_t && r["lock"] == "locked" && r["area"]["request"].as_u64() == Some(long_request)
        })
        .count();
    eprintln!("кадров автоматики после долгого тапа с блокировкой: {locked_after}");
    assert!(locked_after >= 20, "долгий тап держит блокировку: {locked_after}");

    // Инструмент называет те же действия.
    let report = tool::exposure(run.path()).json();
    let named: Vec<&Value> = report["actions"]
        .as_array()
        .expect("действия")
        .iter()
        .filter(|a| a["action"] == "metering_point")
        .collect();
    eprintln!("инструмент: действия {named:?}");
    assert_eq!(named.len(), 2, "инструмент видит оба тапа");
    // Инструмент привязывает тап к кадру, на котором область замера впервые стала точкой этого тапа.
    for (named_action, request) in named.iter().zip([tap_request, long_request]) {
        let first_pointed_seq = frames
            .iter()
            .filter(|r| r["area"]["request"].as_u64() == Some(request))
            .map(|r| r["seq"].as_u64().expect("seq"))
            .min()
            .expect("есть кадр с областью этого тапа");
        let nearest = named_action["nearest_seq"].as_u64().expect("ближайший кадр");
        assert!(
            nearest.abs_diff(first_pointed_seq) <= 1,
            "тап {request}: инструмент назвал кадр {nearest}, область стала точкой на {first_pointed_seq}"
        );
    }
}

/// Ручная белая, К.
const MANUAL_KELVIN: f64 = 4200.0;

/// Подсказки телефона «гуляют»: у каждого кадра своя оценка света (2500…5800 К).
fn wandering_phone_hints(frame: i64) -> camera_contract::frame_passport::CaptureColorHints {
    awb_support::phone_hints_for_white(awb_support::planckian_white(2500.0 + 300.0 * (frame % 12) as f64))
}

#[test]
fn a_manual_white_is_the_origin_in_the_journal_and_the_applied_white_stays_while_the_phone_estimate_wanders() {
    if !tool_available() {
        return;
    }
    let mut setup = ChainSetup::new("chain-white", PipelineDelay::frames(4));
    setup.white = stand::WhiteWiring::EngineOwned;
    let Some(mut stand) = warmed_up(setup) else {
        return;
    };
    stand.rig.hints_by_frame = Some(Box::new(wandering_phone_hints));
    stand
        .handle()
        .set_white(
            camera_contract::control::WhiteBalanceSetting {
                temperature: camera_contract::control::ColorTemperature::from_kelvin(MANUAL_KELVIN)
                    .expect("температура"),
                tint: camera_contract::control::Tint::NEUTRAL,
            },
            camera_contract::white::WhiteTransition::Immediate,
        )
        .expect("команда принята");
    stand.wait_status("белая рукой принята", |status| {
        status.three_a.white.held.origin == camera_contract::white::WhiteOrigin::Manual
    });
    stand.run(60);
    let run = stand.finish();
    assert_eq!(run.file.records_lost, 0);
    // Движок записал белую рукой: состояние с происхождением `manual` и действие человека.
    let states = run.file.of_kind("white_state");
    let manual_state = states.last().expect("состояния белой есть");
    assert_eq!(manual_state["held"]["origin"]["kind"], "manual", "{manual_state}");
    assert!((manual_state["held"]["kelvin"].as_f64().expect("К") - MANUAL_KELVIN).abs() < 1.0);
    let manual_generation = manual_state["generation"].as_u64().expect("поколение указания");
    let actions = run.file.actions("white_manual");
    assert_eq!(actions.len(), 1, "одно действие «белая рукой»: {actions:?}");
    assert!((actions[0]["kelvin"].as_f64().expect("К") - MANUAL_KELVIN).abs() < 1.0);

    // Кадры рендера, применившие указание «рукой» (его поколение и новее): белая одна и та же, пока телефон гуляет.
    let manual_frames: Vec<&Value> = run
        .file
        .of_kind("white_frame")
        .into_iter()
        .filter(|record| {
            record["directive_generation"]
                .as_u64()
                .is_some_and(|g| g >= manual_generation)
        })
        .collect();
    eprintln!("кадров белой после ручного указания: {}", manual_frames.len());
    assert!(
        manual_frames.len() >= 50,
        "кадров белой рукой мало: {}",
        manual_frames.len()
    );
    let mired_of = |record: &Value| record["applied"]["mired"].as_f64().expect("майред применённой белой");
    let expected_mired = 1.0e6 / MANUAL_KELVIN;
    for record in &manual_frames {
        assert!(
            (mired_of(record) - expected_mired).abs() < 0.5,
            "белая ушла от ручной: {record}"
        );
        assert_eq!(record["applied_from"], "directive");
    }
    // Оценка телефона на тех же кадрах менялась: по подсказкам журнала различимо много разных усилений.
    let hint_gains: std::collections::BTreeSet<String> = run
        .file
        .of_kind("white_hint")
        .into_iter()
        .filter(|record| manual_frames.iter().any(|frame| frame["seq"] == record["seq"]))
        .map(|record| record["color_gains"].to_string())
        .collect();
    eprintln!("разных оценок телефона за те же кадры: {}", hint_gains.len());
    assert!(
        hint_gains.len() >= 8,
        "оценка телефона почти не менялась: {}",
        hint_gains.len()
    );

    // Инструмент говорит то же самое по кадрам.
    let white = tool::white_per_frame(run.path()).json();
    let rows = white["rows"].as_array().expect("кадры белой");
    let manual_rows: Vec<&Value> = rows.iter().filter(|row| row["origin"] == "manual").collect();
    eprintln!(
        "инструмент: кадров с происхождением manual {}, пример {}",
        manual_rows.len(),
        manual_rows[0]
    );
    assert!(manual_rows.len() >= 50);
    for row in &manual_rows {
        assert!(
            (row["mired"].as_f64().expect("майред") - expected_mired).abs() < 0.5,
            "{row}"
        );
        assert_eq!(row["has_hint"], true, "на кадре есть оценка телефона: {row}");
    }
    let distinct_gains: std::collections::BTreeSet<String> =
        manual_rows.iter().map(|row| row["color_gains"].to_string()).collect();
    assert!(
        distinct_gains.len() >= 8,
        "инструмент не видит гуляющую оценку телефона"
    );
}
