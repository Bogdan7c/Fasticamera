//! Сквозной тест сводки шейдера «чёрного ящика» (flight-recorder 01a, пакет R): настоящая видеоцепочка на GPU ПК с
//! включённым слоем «Обработка и зум» → настоящий журнал → настоящий `.mov` → инструмент на ПК
//! (`scripts/flight_recorder.py`), которым пользуется агент.
//!
//! Что доказывается (то, что напечатал инструмент, а не вызов функций):
//! 1. журнал несёт по сводке `video_tail` на каждый шаг видео, а `reconcile` по-прежнему сводит журнал с файлом (код 0):
//!    слой не ломает основу;
//! 2. `at --file-time` называет кадр середины файла и печатает его сводку видео-хвоста;
//! 3. `zones --stage video_tail --field luma_q1023_sum --file-time` печатает таблицу зон 4×4 ТОГО ЖЕ кадра (его `seq`
//!    совпадает с кадром, который назвал `at`).
//!
//! Цепочка здесь `256×144` (на кадре меньше рабочих групп хвоста меньше, чем зон: сетка 4×4 урезалась бы).
//! Нет GPU или внешних программ (`ffmpeg`, `ffprobe`, `python3`) — явная строка `SKIP` и выход.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

#[path = "../../render-loop/tests/support/mod.rs"]
mod support;
#[path = "../../render-loop/tests/video_path_rig/mod.rs"]
mod video_path_rig;
#[path = "../../render-loop/tests/viewfinder_rig/mod.rs"]
mod viewfinder_rig;
#[path = "../../render-loop/tests/vulkan_support/mod.rs"]
mod vulkan_support;

mod video_mov_support;

use frame_journal::{JournalLayer, LayerSet, SummaryGridSide};
use serde_json::Value;
use video_mov_support::hevc::ClipSize;
use video_mov_support::journal::JournalMode;
use video_mov_support::stand::{MovStand, ScreenLoad, StandSetup, StandVariant};
use video_mov_support::tool;

/// Кадров в записи: хватает на несколько кругов кольца слотов шагов.
const FRAMES: usize = 40;

fn read_journal_lines(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

#[test]
fn a_recording_with_the_layer_on_shows_the_summary_of_the_frame_at_a_file_time_and_still_reconciles() {
    if let Some(reason) = tool::external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let variant = StandVariant {
        clip: ClipSize {
            width: 256,
            height: 144,
        },
        layers: LayerSet::empty().with(JournalLayer::ProcessingZoom),
        grid_side: SummaryGridSide::new(4).expect("4 — допустимая сторона"),
    };
    let Some(mut stand) = MovStand::start_with(
        StandSetup {
            label: "summary-e2e",
            journal: JournalMode::Enabled,
            frames: FRAMES,
            screen: ScreenLoad::Idle,
        },
        variant,
    ) else {
        return;
    };
    for index in 0..FRAMES {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
    let run = stand.finish_steady();
    let journal = run.journal.as_ref().expect("журнал включён: файл есть");
    assert_eq!(journal.records_lost, 0, "очередь журнала не переполнилась");

    // 1. Сводка на каждый шаг, ключи те же, что у шагов; основа цела.
    let lines = read_journal_lines(&journal.path);
    let of_kind = |kind: &str| lines.iter().filter(|line| line["k"] == kind).collect::<Vec<_>>();
    let steps = of_kind("video_step");
    assert_eq!(steps.len(), FRAMES, "шаг на каждый кадр");
    // Две стадии слоя: хвост видеоцепочки и уровни (передний проход или первый проход шумодава).
    for stage in ["video_tail", "front_levels"] {
        let of_stage = of_kind("shader_summary")
            .into_iter()
            .filter(|summary| summary["stage"] == stage)
            .count();
        assert_eq!(of_stage, steps.len(), "по сводке стадии {stage} на шаг");
    }
    let summaries: Vec<_> = of_kind("shader_summary")
        .into_iter()
        .filter(|summary| summary["stage"] == "video_tail")
        .collect();
    for summary in &summaries {
        assert_eq!(summary["grid"], serde_json::json!([4, 4]), "{summary}");
        assert!(
            steps
                .iter()
                .any(|step| step["seq"] == summary["seq"] && step["sensor_ns"] == summary["sensor_ns"]),
            "у сводки есть шаг с тем же кадром: {summary}"
        );
    }
    let reconcile = tool::reconcile(&journal.path, &run.video_path, false);
    reconcile.print("reconcile");
    assert_eq!(
        reconcile.exit_code, 0,
        "слой сводок не ломает сверку с файлом: {}",
        reconcile.stdout
    );

    // 2. Кадр в середине файла и его сводка.
    let packets = tool::probe_video_packets(&run.video_path);
    assert_eq!(packets.len(), FRAMES, "в файле пакет на кадр");
    let file_time = format!("{:.6}", packets[packets.len() / 2].pts_us as f64 / 1e6);
    let png = run.video_path.with_file_name("middle.png");
    let at_json = tool::at_file_time(&journal.path, &file_time, &run.video_path, &png);
    assert_eq!(at_json.exit_code, 0, "{}", at_json.stdout);
    let located = at_json.json();
    let seq = located["frame"]["seq"].clone();
    let digests = located["records"]["shader_summary"].as_array().expect("сводки кадра");
    assert_eq!(digests.len(), 2, "у кадра две сводки: хвост и уровни: {located}");
    let stages: Vec<_> = digests.iter().filter_map(|digest| digest["stage"].as_str()).collect();
    assert!(
        stages.contains(&"video_tail") && stages.contains(&"front_levels"),
        "{stages:?}"
    );
    let at_text = tool::at_file_time_text(&journal.path, &file_time, &run.video_path, &png);
    at_text.print("at (текст)");
    assert_eq!(at_text.exit_code, 0, "{}", at_text.stdout);
    assert!(
        at_text.stdout.contains("сводка video_tail/") && at_text.stdout.contains("сетка 4x4"),
        "`at` печатает сводку видео-хвоста кадра: {}",
        at_text.stdout
    );
    assert!(
        at_text.stdout.contains("luma_q1023_sum="),
        "и её числа: {}",
        at_text.stdout
    );
    assert!(
        at_text.stdout.contains("сводка front_levels/") && at_text.stdout.contains("level_q1023_sum="),
        "и сводку уровней того же кадра: {}",
        at_text.stdout
    );

    // 3. Таблица зон 4×4 того же кадра.
    let zones_text = tool::zones_at_file_time(&journal.path, "video_tail", "luma_q1023_sum", &file_time, false);
    zones_text.print("zones");
    assert_eq!(zones_text.exit_code, 0, "{}{}", zones_text.stdout, zones_text.stderr);
    for row in ["r0 ", "r1 ", "r2 ", "r3 "] {
        assert!(
            zones_text.stdout.contains(row),
            "в таблице есть строка {row}: {}",
            zones_text.stdout
        );
    }
    assert!(
        !zones_text.stdout.contains("r4 "),
        "строк ровно четыре: {}",
        zones_text.stdout
    );
    let zones = tool::zones_at_file_time(&journal.path, "video_tail", "luma_q1023_sum", &file_time, true).json();
    assert_eq!(zones["seq"], seq, "таблица того же кадра, что назвал `at`: {zones}");
    assert_eq!(zones["grid"], serde_json::json!([4, 4]));
    let values = zones["zones"].as_array().expect("значения зон");
    assert_eq!(values.len(), 16, "4×4 зон");
    assert!(
        values
            .iter()
            .all(|zone| zone["raw"].as_u64().is_some_and(|raw| raw > 0)),
        "серый кадр: яркость каждой зоны посчитана и не нулевая: {zones}"
    );

    // 4. Таблица зон уровней (стадия `front_levels`) того же кадра.
    let levels_text = tool::zones_at_file_time(&journal.path, "front_levels", "level_q1023_sum", &file_time, false);
    levels_text.print("zones (уровни)");
    assert_eq!(levels_text.exit_code, 0, "{}{}", levels_text.stdout, levels_text.stderr);
    for row in ["r0 ", "r1 ", "r2 ", "r3 "] {
        assert!(
            levels_text.stdout.contains(row),
            "в таблице уровней есть строка {row}: {}",
            levels_text.stdout
        );
    }
    assert!(levels_text.stdout.contains("сетка 1x4"), "{}", levels_text.stdout);
    let levels = tool::zones_at_file_time(&journal.path, "front_levels", "level_q1023_sum", &file_time, true).json();
    assert_eq!(levels["seq"], seq, "таблица уровней того же кадра: {levels}");
    assert_eq!(levels["stage"], "front_levels");
    // Сетка уровней считается в ячейках поля сенсора, а сенсор стенда крошечный (64×48 → 32×24 ячеек): в ширину
    // помещается одна рабочая группа (32 ячейки), поэтому видеокарта урезает выбранную 4×4 до 1×4 и записывает
    // ЭФФЕКТИВНУЮ сетку; инструмент печатает именно её.
    assert_eq!(levels["grid"], serde_json::json!([1, 4]), "{levels}");
    let level_values = levels["zones"].as_array().expect("значения зон");
    assert_eq!(level_values.len(), 4, "1×4 зон уровней");
    assert!(
        level_values
            .iter()
            .all(|zone| zone["raw"].as_u64().is_some_and(|raw| raw > 0)),
        "серый кадр: яркость уровней в каждой зоне посчитана: {levels}"
    );
}
