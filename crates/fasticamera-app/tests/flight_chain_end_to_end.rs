//! Сквозные проверки «чёрного ящика» автоматики (flight-recorder 05, пакет P9): НАСТОЯЩИЙ движок камеры (наш AE) +
//! НАСТОЯЩИЙ рендер (RADV headless) + НАСТОЯЩИЙ журнал + НАСТОЯЩИЙ поток кадров, а на готовом файле журнала — НАСТОЯЩИЙ
//! инструмент агента (`scripts/flight_recorder.py`). Тест играет только камеру (стенд `flight_chain_end_to_end/stand.rs`).
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * ступенька яркости сцены оставляет в журнале цепочку «замер → предложение → ворота → запрос → кадр», а задержка в
//!   кадрах, которую называет инструмент, РАВНА той, что задана стендом, — для двух разных задержек и на двух путях рендера;
//! * тап превращает область замера в точку (действие основы и `ae_frame.area`), долгий тап — в блокировку;
//! * ручное белое: `white_state.origin = manual`, применённое белое кадров не двигается, когда телефон меняет оценку;
//! * подложенный сбой камеры (ISO вдвое меньше запрошенного; потеря метки) называется в `anomalies` с кадром и числами;
//! * плитки замера: `zones --stage ae_tiles` печатает те же числа, что эталон CPU;
//! * счётчики старой диагностики сходятся с журналом (`summary`, сверка `three_a`).
//!
//! Тесты печатают ключевые числа (`--nocapture`).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]
#![allow(
    dead_code,
    reason = "стенды render-loop общие: каждый тестовый файл берёт свою часть"
)]

#[path = "../../render-loop/tests/ae_rig/mod.rs"]
mod ae_rig;
#[path = "../../render-loop/tests/awb_support/mod.rs"]
mod awb_support;
#[path = "../../render-loop/tests/flight_journal_rig/mod.rs"]
mod flight_journal_rig;
#[path = "../../render-loop/tests/support/mod.rs"]
mod support;
#[path = "../../render-loop/tests/video_path_rig/mod.rs"]
mod video_path_rig;
#[path = "../../render-loop/tests/vulkan_support/mod.rs"]
mod vulkan_support;
#[path = "../../render-loop/tests/white_engine/mod.rs"]
mod white_engine;

#[path = "flight_chain_end_to_end/stand.rs"]
mod stand;
#[path = "flight_chain_end_to_end/tool.rs"]
mod tool;

use serde_json::Value;
use stand::{ChainSetup, ChainStand, PipelineDelay, RenderPath};

/// Кадров прогрева: AE сходится от стартовой экспозиции к сцене.
const WARMUP_FRAMES: usize = 90;
/// Кадров после ступеньки: хватает, чтобы дошли предложение, запрос и первые кадры с ним.
const FRAMES_AFTER_STEP: usize = 90;

/// Нет `python3` — тест осознанно пропущен строкой `SKIP`.
fn tool_available() -> bool {
    match tool::python_missing() {
        Some(reason) => {
            eprintln!("SKIP: {reason}");
            false
        }
        None => true,
    }
}

/// Запускает стенд, прогревает AE и возвращает его. `None` — GPU пропущен.
fn warmed_up(setup: ChainSetup) -> Option<ChainStand> {
    let mut stand = ChainStand::start(setup)?;
    stand.resume();
    stand.run(WARMUP_FRAMES);
    Some(stand)
}

/// Запись `k` журнала с полем `field == value`.
fn of_kind_where<'a>(file: &'a flight_journal_rig::JournalFile, kind: &str, field: &str, value: u64) -> Vec<&'a Value> {
    file.of_kind(kind)
        .into_iter()
        .filter(|record| record[field].as_u64() == Some(value))
        .collect()
}

/// Ступенька света: журнал называет цепочку, инструмент называет задержку, равную заданной стендом.
fn assert_step_chain_with_delay(delay_frames: usize, path: RenderPath, label: &'static str) {
    if !tool_available() {
        return;
    }
    let mut setup = ChainSetup::new(label, PipelineDelay::frames(delay_frames));
    setup.render_path = path;
    let Some(mut stand) = warmed_up(setup) else {
        return;
    };
    let step_frame = stand.rig.frame;
    stand.rig.light *= 4.0; // сцена светлее на 2 EV: замер сдвинется, предложение и запрос последуют
    stand.run(FRAMES_AFTER_STEP);
    // Что стенд знает о запросах: на каком кадре каждый встал и на каком его первый кадр (независимо от инструмента).
    let first_standing: std::collections::BTreeMap<u64, usize> = (1..=64)
        .filter_map(|ticket| {
            let ticket = camera_contract::request_ticket::RequestTicket::from_raw(ticket);
            stand.first_frame_standing(ticket).map(|frame| (ticket.get(), frame))
        })
        .collect();
    let carry_lag = stand.carry_lag_frames();
    let run = stand.finish();
    assert_eq!(run.file.records_lost, 0, "журнал ничего не потерял");

    let report = tool::exposure(run.path()).json();
    let chains = &report["chains"];
    // Контроль: у честной камеры нет ни расхождения «запрошено/применено», ни потерянных меток — иначе инструмент ложно
    // обвиняет (и подложенный сбой ниже ничего бы не доказывал).
    assert_eq!(
        chains["mismatches"],
        serde_json::json!([]),
        "честная камера: расхождений нет"
    );
    assert_eq!(
        report["stamps"]["lost_frames"],
        serde_json::json!([]),
        "честная камера: меток не теряет"
    );
    let anomalies = tool::AnomalyReport::from_run(&tool::anomalies(run.path()));
    for kind in [
        "exposure_applied_mismatch",
        "exposure_stamp_lost_run",
        "exposure_request_late",
    ] {
        assert!(
            anomalies.of_kind(kind).is_empty(),
            "честная камера, а инструмент назвал {kind}: {:?}",
            anomalies.of_kind(kind)
        );
    }
    if path == RenderPath::VideoSteps {
        // Видеопуть действительно шёл: шаги видео приняты, и у каждого есть кадр автоматики с тем же `seq`.
        let steps: std::collections::BTreeSet<u64> = run
            .file
            .of_kind("video_step")
            .into_iter()
            .filter(|record| record["outcome"] == "submitted")
            .map(|record| record["seq"].as_u64().expect("seq шага"))
            .collect();
        let ae_frames: std::collections::BTreeSet<u64> = run
            .file
            .of_kind("ae_frame")
            .into_iter()
            .map(|record| record["seq"].as_u64().expect("seq кадра автоматики"))
            .collect();
        eprintln!("шагов видео {}, кадров автоматики {}", steps.len(), ae_frames.len());
        assert!(steps.len() >= WARMUP_FRAMES, "шагов видео мало: {}", steps.len());
        assert!(steps.is_subset(&ae_frames), "у шага видео нет ae_frame");
    }
    eprintln!(
        "задержка стенда {delay_frames}, путь {path:?}: запросов {}, отправлено {}, с кадрами {}, задержки {}",
        chains["requests"], chains["submitted"], chains["with_frames"], chains["latency"]
    );
    let entries = chains["entries"].as_array().expect("цепочки по запросам");
    let step_sensor_ns = stand::sensor_ns_of_frame(step_frame);

    // Цепочки, начатые замером ПОСЛЕ ступеньки: каждая обязана быть целой и с задержкой стенда.
    let after_step: Vec<&Value> = entries
        .iter()
        .filter(|entry| {
            entry["source"] == "auto"
                && entry["submitted"] == true
                && entry["measured_sensor_ns"]
                    .as_i64()
                    .is_some_and(|ns| ns >= step_sensor_ns)
        })
        .collect();
    assert!(
        !after_step.is_empty(),
        "после ступеньки нет ни одной авто-цепочки: {entries:?}"
    );
    for entry in &after_step {
        eprintln!("  цепочка: {entry}");
        assert_eq!(entry["metering_verdict"], "accepted", "замер принят: {entry}");
        assert_eq!(
            entry["review_verdict"], "accepted_replanned",
            "ворота движка перепланировали: {entry}"
        );
        assert!(
            entry["proposal_seq"].is_u64(),
            "предложение опубликовано на кадре: {entry}"
        );
        assert_eq!(
            entry["latency_basis"], "frame_number",
            "задержка названа числом: {entry}"
        );
        assert_eq!(
            entry["latency_frames"].as_u64(),
            u64::try_from(delay_frames).ok(),
            "инструмент назвал не ту задержку, что задал стенд: {entry}"
        );
    }

    // Независимая от инструмента проверка тех же чисел по строкам журнала для первой цепочки после ступеньки.
    let first = after_step[0];
    let ticket = first["ticket"].as_u64().expect("номер запроса");
    assert_chain_in_journal_lines(&run.file, first, step_sensor_ns);
    let request = of_kind_where(&run.file, "ae_request", "ticket", ticket)
        .into_iter()
        .find(|record| record["cause"] == "submitted")
        .expect("ae_request отправки");
    let anchor_frame_number = request["last_result"]["frame_number"].as_i64().expect("якорь");
    let first_with_ticket = of_kind_where(&run.file, "exposure_frame", "ticket", ticket)
        .into_iter()
        .min_by_key(|record| record["sensor_ns"].as_i64())
        .expect("кадр с номером запроса есть");
    // Первый кадр с номером запроса — ровно через `lag` кадров после того, как запрос встал у бэкенда (знает стенд).
    let carried_frame = first_standing[&ticket] + carry_lag;
    assert_eq!(
        first_with_ticket["sensor_ns"].as_i64(),
        Some(stand::sensor_ns_of_frame(i64::try_from(carried_frame).expect("кадр"))),
        "первый кадр запроса {ticket} — кадр стенда {carried_frame}"
    );
    let first_camera_frame = run
        .file
        .of_kind("camera_frame")
        .into_iter()
        .find(|record| record["seq"] == first_with_ticket["seq"])
        .expect("camera_frame первого кадра запроса");
    let measured_by_journal = first_camera_frame["frame_number"].as_i64().expect("номер кадра") - anchor_frame_number;
    assert_eq!(
        usize::try_from(measured_by_journal).ok(),
        Some(delay_frames),
        "по строкам журнала: номер первого кадра с запросом минус номер якоря"
    );
}

/// Цепочка по самим строкам журнала (без инструмента): замер сдвинул яркость сцены на ступеньку, предложение опубликовано на
/// кадре, ворота движка приняли его и перепланировали — все три записи называют ОДИН измеренный кадр.
fn assert_chain_in_journal_lines(file: &flight_journal_rig::JournalFile, chain: &Value, step_sensor_ns: i64) {
    let measured_ns = chain["measured_sensor_ns"].as_i64().expect("измеренный кадр");
    let metering: Vec<&Value> = file.of_kind("ae_metering");
    let scene_log2 = |record: &Value| {
        record["measurement"]["scene_log2_luminance"]
            .as_f64()
            .expect("яркость сцены замера")
    };
    let measured = metering
        .iter()
        .find(|record| record["sensor_ns"].as_i64() == Some(measured_ns))
        .expect("замер измеренного кадра");
    assert_eq!(measured["verdict"], "accepted");
    let before_step = metering
        .iter()
        .rev()
        .find(|record| {
            record["sensor_ns"].as_i64().is_some_and(|ns| ns < step_sensor_ns) && record["verdict"] == "accepted"
        })
        .expect("последний принятый замер до ступеньки");
    let shift_ev = scene_log2(measured) - scene_log2(before_step);
    eprintln!("яркость сцены в замере сдвинулась на {shift_ev:.2} EV (ступенька света: +2 EV)");
    assert!((shift_ev - 2.0).abs() < 0.4, "замер не увидел ступеньку: {shift_ev}");

    let proposal_frames: Vec<&Value> = file
        .of_kind("ae_frame")
        .into_iter()
        .filter(|record| record["proposal"]["measured_sensor_ns"].as_i64() == Some(measured_ns))
        .collect();
    assert_eq!(
        proposal_frames.len(),
        1,
        "предложение по замеру опубликовано ровно на одном кадре"
    );
    assert_eq!(
        proposal_frames[0]["seq"], chain["proposal_seq"],
        "инструмент назвал тот же кадр предложения"
    );
    let reviews: Vec<&Value> = file
        .of_kind("ae_proposal_review")
        .into_iter()
        .filter(|record| record["measured_sensor_ns"].as_i64() == Some(measured_ns))
        .collect();
    assert_eq!(reviews.len(), 1, "ворота движка вынесли один вердикт");
    assert_eq!(reviews[0]["verdict"], "accepted_replanned");
    // Сцена светлее — цель экспозиции ниже (AE движется к ней шагами, поэтому сдвиг одного предложения меньше ступеньки).
    let shift = reviews[0]["shift_ev"].as_f64().expect("сдвиг цели");
    assert!(
        shift < -0.05,
        "цель не опустилась после светлой ступеньки: {}",
        reviews[0]
    );
}

#[test]
fn a_brightness_step_leaves_the_whole_chain_and_the_tool_names_the_delay_the_stand_set_3_frames() {
    assert_step_chain_with_delay(3, RenderPath::Viewfinder, "chain-delay-3");
}

#[test]
fn a_brightness_step_leaves_the_whole_chain_and_the_tool_names_the_delay_the_stand_set_8_frames() {
    assert_step_chain_with_delay(8, RenderPath::Viewfinder, "chain-delay-8");
}

#[test]
fn the_same_chain_holds_on_the_video_steps_path_with_the_delay_the_stand_set_3_frames() {
    assert_step_chain_with_delay(3, RenderPath::VideoSteps, "chain-video-delay-3");
}

#[test]
fn the_same_chain_holds_on_the_video_steps_path_with_the_delay_the_stand_set_8_frames() {
    assert_step_chain_with_delay(8, RenderPath::VideoSteps, "chain-video-delay-8");
}

/// Тап по левой половине кадра, середина по вертикали (как у `tap_point_end_to_end`).
const TAP_X: f32 = 0.25;
const TAP_Y: f32 = 0.5;

#[path = "flight_chain_end_to_end/controls.rs"]
mod controls;
#[path = "flight_chain_end_to_end/faults.rs"]
mod faults;
#[path = "flight_chain_end_to_end/inputs.rs"]
mod inputs;
#[path = "flight_chain_end_to_end/tool_checks.rs"]
mod tool_checks;
