//! Сквозной тест повтора состояния обработки (flight-recorder 04, пакет F3, FR36): файл журнала начинается ПОЗЖЕ окна
//! предыстории, когда камера работает давно и ничего не менялось. Настоящая видеоцепочка на GPU ПК с шумодавом и слоями
//! «Denoise & Motion» и «Обработка и зум» → настоящий журнал → настоящий `.mov` → инструмент на ПК.
//!
//! Что доказывается (то, что лежит в файле и что напечатал инструмент):
//! 1. в файле есть запись `processing_params` с причиной `journal_file_start` на ПЕРВОМ кадре файла, с пустым `changed` и
//!    полными значениями (раньше файл не содержал ни одной записи об обработке: пересчёт остался за окном предыстории);
//! 2. `summary --video-budget` сходится: повтор не считается пересчётом параметров, счётчик `params_resolved` старой
//!    диагностики за запись равен нулю, и журнал насчитывает ровно нуль пересчётов.
//!
//! Нет GPU или внешних программ (`ffmpeg`, `ffprobe`, `python3`) — явная строка `SKIP` и выход.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

#[path = "../../render-loop/tests/denoise_rig/mod.rs"]
mod denoise_rig;
#[path = "../../render-loop/tests/denoise_stage_rig/scenes.rs"]
mod denoise_scenes;
#[path = "../../render-loop/tests/lens_flip_rig/mod.rs"]
mod lens_flip_rig;
#[path = "../../render-loop/tests/live_orientation_rig/mod.rs"]
mod live_orientation_rig;
#[path = "../../render-loop/tests/support/mod.rs"]
mod support;
#[path = "../../render-loop/tests/video_path_rig/mod.rs"]
mod video_path_rig;
#[path = "../../render-loop/tests/viewfinder_rig/mod.rs"]
mod viewfinder_rig;
#[path = "../../render-loop/tests/vulkan_support/mod.rs"]
mod vulkan_support;
#[path = "../../render-loop/tests/zoom_switch_rig/mod.rs"]
mod zoom_switch_rig;

mod video_denoise_support;
mod video_mov_support;

use serde_json::{Value, json};
use video_denoise_support::scene;
use video_denoise_support::{DenoiseRecordingPlan, JournalStart, record};
use video_mov_support::tool;

const PRE_ROLL_FRAMES: usize = 12;
const RECORDED_FRAMES: usize = 40;

fn journal_lines(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("файл журнала читается")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

#[test]
fn a_journal_file_that_starts_after_the_prehistory_still_says_what_processing_is_in_force_and_reconciles() {
    if let Some(reason) = tool::external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let Some(run) = record(DenoiseRecordingPlan {
        label: "denoise-e2e-late-journal",
        scene: scene::product_scene,
        grid_side: 8,
        pre_roll_frames: PRE_ROLL_FRAMES,
        recorded_frames: RECORDED_FRAMES,
        zoom_after_recorded_frame: None,
        journal_start: JournalStart::AfterPreRollPastThePrehistory,
    }) else {
        return;
    };
    assert_eq!(run.journal.records_lost, 0, "очереди журнала не переполнились");

    let lines = journal_lines(&run.journal.path);
    let params: Vec<&Value> = lines.iter().filter(|line| line["k"] == "processing_params").collect();
    assert_eq!(
        params.len(),
        1,
        "поток открыт раньше окна предыстории и ничего не менялось: в файле одна запись об обработке — повтор: {params:?}"
    );
    let repeat = params[0];
    assert_eq!(repeat["cause"], "journal_file_start", "{repeat}");
    assert_eq!(repeat["changed"], json!([]), "повтор ничего не меняет");
    assert_eq!(
        repeat["seq"].as_u64(),
        Some(PRE_ROLL_FRAMES as u64),
        "повтор — на первом кадре, обработанном после начала файла (кадры с нуля, предыстория — 12 кадров)"
    );
    for field in [
        "white_xy",
        "wb_gains",
        "black",
        "white_level",
        "ccm",
        "gamut",
        "output_profile",
        "tone_base",
        "stages",
    ] {
        assert!(
            !repeat[field].is_null(),
            "повтор несёт полное значение `{field}`: {repeat}"
        );
    }
    assert!(
        lines.iter().all(|line| line["k"] != "stream_change"),
        "смены потока в файле нет: без повтора инструмент не узнал бы об обработке ничего"
    );

    // Вопрос владельца к инструменту: какая обработка была в силе на первом кадре файла? До пакета F3 ответ был «параметров в
    // журнале нет» (пересчёт остался за окном предыстории).
    let packets = tool::probe_video_packets(&run.video_path);
    assert_eq!(
        packets.len(),
        RECORDED_FRAMES,
        "в файле пакет на каждый записанный кадр"
    );
    let first_frame_time = format!("{:.6}", packets[0].pts_us as f64 / 1e6);
    let png = run.video_path.with_file_name("first.png");
    let at = tool::at_file_time(&run.journal.path, &first_frame_time, &run.video_path, &png);
    assert_eq!(at.exit_code, 0, "{}", at.stdout);
    let in_force = &at.json()["records"]["processing"]["params"];
    assert!(
        !in_force.is_null(),
        "инструмент называет обработку в силе на первом кадре файла"
    );
    assert_eq!(in_force["cause"], "journal_file_start", "{in_force}");
    assert_eq!(in_force["seq"], repeat["seq"], "это та самая запись повтора");

    // Сверка со старой диагностикой: повтор не пересчёт, окно записи пересчётов не видело.
    let section = run.counters.denoiser_section();
    assert_eq!(
        section["delta_until_stop"]["params_resolved"], 0,
        "старый счётчик: за запись пересчётов не было"
    );
    let report_path = run.video_path.with_file_name("video_budget.json");
    std::fs::write(&report_path, json!({ "denoiser": section }).to_string()).expect("отчёт записан");
    let summary = tool::summary_with_video_budget(&run.journal.path, &report_path);
    assert_eq!(summary.exit_code, 0, "{}", summary.stdout);
    let reconciliation = &summary.json()["denoise"]["reconciliation"];
    assert_eq!(reconciliation["verdict"], "ok", "{reconciliation}");
    let counters = reconciliation["counters"].as_array().expect("счётчики");
    let resolved = counters
        .iter()
        .find(|entry| entry["counter"] == "params_resolved")
        .expect("счётчик params_resolved сверен");
    assert_eq!(
        (
            resolved["journal"].as_u64(),
            resolved["report"].as_u64(),
            resolved["ok"].as_bool()
        ),
        (Some(0), Some(0), Some(true)),
        "повтор `journal_file_start` пересчётом не считается: {resolved}"
    );
}
