//! Сквозной тест шумодава «чёрного ящика» (flight-recorder 04, пакет P4b): настоящая видеоцепочка на GPU ПК с ВКЛЮЧЁННЫМ
//! шумодавом (продукт 1080p60: временной слой, совмещение, пространственный `chroma_half3x3`) и слоями журнала «Denoise &
//! Motion» и «Обработка и зум», сетка зон 8×8 → настоящий журнал → настоящий `.mov` → инструмент на ПК
//! (`scripts/flight_recorder.py`), которым пользуется агент.
//!
//! Сцена (`video_denoise_support/scene.rs`): движущийся предмет (~2 % кадра), слабая заплатка, сдвигающаяся на долю пикселя за
//! кадр (скрытое подмешивание), подложенный сбой — внезапный сдвиг всей сцены на 48 px на кадре 60, которого гироскоп стенда
//! не видит, и смена плана зума посреди записи.
//!
//! Что доказывается (то, что напечатал инструмент, сверено с независимым источником — `ffprobe`, сценой и старыми счётчиками):
//! 1. критерий выхода 2: `anomalies` САМ находит сбой и называет кадр (`seq`) и время файла, равное времени пакета этого кадра
//!    по `ffprobe`; других находок шумодава нет (предмет и зум провалами не названы); `reconcile` сходится;
//! 2. команда `denoise` перечисляет сбой на том же кадре, а `at --file-time` печатает раздел шумодава этого кадра: запись
//!    процессора («сложен, сброса нет»), вердикт видеокарты (запасной гироскоп) с плитками, сводки четырёх стадий;
//! 3. `zones --view plastic` на кадре после того, как заплатка устоялась: зоны заплатки помечены скрытым подмешиванием, фон и
//!    предмет — нет, а чистка яркости видна в зонах предмета;
//! 4. смена плана зума: запись `zoom_plan_changed` и план нового кадра (чёткий, кроп уже), а память перенесена в новую сетку,
//!    не сброшена;
//! 5. `summary --video-budget`: раздел `denoiser` собран из `RenderStatus.viewfinder.denoise` до и после записи в точной форме
//!    сценария; журнал сходится со старыми счётчиками, а искажённый отчёт обнаруживается.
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
use video_denoise_support::scene::{self, JUMP_AT_FRAME};
use video_denoise_support::{DenoiseRecording, DenoiseRecordingPlan, JournalStart, record, sensor_ns_of};
use video_mov_support::tool::{self, ProbedPacket};
use zoom_switch_rig::SceneGenerator;

/// Кадры предыстории (до кодера) и записи; команда зума `2×` — после этого по счёту кадра записи (план сменится позже).
const PRE_ROLL_FRAMES: usize = 12;
const RECORDED_FRAMES: usize = 118;
const ZOOM_AFTER_RECORDED_FRAME: usize = 70;
/// Кадр (по `seq`) устоявшейся заплатки: до сбоя (кадр 60) и до зума, предмет уже далеко от заплатки.
const SETTLED_PATCH_SEQ: i64 = 45;

/// Что нашёл инструмент на записи: файл журнала, файл видео и пакеты `ffprobe`.
struct Stand {
    run: DenoiseRecording,
    packets: Vec<ProbedPacket>,
}

impl Stand {
    /// Записывает основную сцену (предмет, заплатка, сбой, зум). `None` — нет GPU или внешних программ (явная строка `SKIP`).
    fn record() -> Option<Self> {
        Self::record_scene("denoise-e2e", scene::product_scene, Some(ZOOM_AFTER_RECORDED_FRAME))
    }

    /// Записывает сцену `scene` (зум `2×` после кадра записи `zoom_after`, если задан).
    fn record_scene(label: &'static str, scene: SceneGenerator, zoom_after: Option<usize>) -> Option<Self> {
        if let Some(reason) = tool::external_tools_missing() {
            eprintln!("SKIP: {reason}");
            return None;
        }
        let run = record(DenoiseRecordingPlan {
            label,
            scene,
            grid_side: 8,
            pre_roll_frames: PRE_ROLL_FRAMES,
            recorded_frames: RECORDED_FRAMES,
            zoom_after_recorded_frame: zoom_after,
            journal_start: JournalStart::BeforeFirstFrame,
        })?;
        assert_eq!(run.journal.records_lost, 0, "очереди журнала не переполнились");
        let packets = tool::probe_video_packets(&run.video_path);
        assert_eq!(
            packets.len(),
            RECORDED_FRAMES,
            "в файле пакет на каждый записанный кадр"
        );
        Some(Self { run, packets })
    }

    /// Пакет файла, в который кодер положил кадр камеры номер `number` (счёт с `1`): кадры идут в файл подряд с первого
    /// записанного.
    fn packet_of_frame(&self, number: i64) -> &ProbedPacket {
        let index = usize::try_from(number - self.run.first_recorded_frame).expect("кадр записан");
        &self.packets[index]
    }

    /// Время пакета кадра в файле, секунды (так его печатает инструмент: шесть знаков).
    fn file_time_of_frame(&self, number: i64) -> f64 {
        self.packet_of_frame(number).pts_us as f64 / 1e6
    }

    fn file_time_arg(&self, number: i64) -> String {
        format!("{:.6}", self.file_time_of_frame(number))
    }

    fn journal(&self) -> &std::path::Path {
        &self.run.journal.path
    }
}

/// `seq` журнала кадра камеры номер `number`: счёт кадров журнала идёт с нуля.
fn seq_of(number: i64) -> u64 {
    u64::try_from(number - 1).expect("номер кадра с единицы")
}

fn numbers(value: &Value, what: &str) -> Vec<f64> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{what} не массив: {value}"))
        .iter()
        .map(|item| item.as_f64().expect("число"))
        .collect()
}

/// Прямоугольник сенсора `rect` в ячейках выхода шумодава: `crop` — окно чтения на сенсоре (`zoom_plan.crop`: `x, y, w, h`),
/// `cells` — размер выхода в ячейках. Выход лежит в ориентации сенсора, поэтому перевод — масштаб и сдвиг.
fn cells_of_sensor_rect(crop: &[f64], cells: &[f64], rect: [f64; 4]) -> [f64; 4] {
    let (scale_x, scale_y) = (cells[0] / crop[2], cells[1] / crop[3]);
    [
        (rect[0] - crop[0]) * scale_x,
        (rect[1] - crop[1]) * scale_y,
        (rect[2] - crop[0]) * scale_x,
        (rect[3] - crop[1]) * scale_y,
    ]
}

/// Какая доля зоны `zone` (`[x0, y0, x1, y1)` в ячейках) лежит внутри прямоугольника `rect` (в ячейках).
fn coverage_of_zone(zone: &[f64], rect: [f64; 4]) -> f64 {
    let width = (zone[2].min(rect[2]) - zone[0].max(rect[0])).max(0.0);
    let height = (zone[3].min(rect[3]) - zone[1].max(rect[1])).max(0.0);
    width * height / ((zone[2] - zone[0]) * (zone[3] - zone[1]))
}

#[test]
fn an_unseen_scene_jump_is_found_by_the_tool_at_its_frame_and_the_file_time_of_that_frame() {
    let Some(stand) = Stand::record() else { return };
    let (journal, video) = (stand.journal(), &stand.run.video_path);

    // Основа цела: каждый записанный кадр есть и в журнале, и в файле.
    let reconcile = tool::reconcile(journal, video, false);
    reconcile.print("reconcile");
    assert_eq!(
        reconcile.exit_code, 0,
        "слои шумодава не ломают сверку с файлом: {}",
        reconcile.stdout
    );

    // Критерий выхода 2: инструмент находит сбой САМ. Ждём ровно одну находку шумодава — на кадре сбоя; предмет (~2 % кадра),
    // заплатка, смена плана зума и первый кадр цепочки находками не становятся.
    let anomalies = tool::anomalies(journal, true);
    let report = tool::AnomalyReport::from_run(&anomalies);
    eprintln!("аномалии по видам: {}", report.kinds_summary());
    let denoise_findings: Vec<&Value> = report
        .items
        .iter()
        .filter(|item| {
            item["kind"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("denoise_") || kind.starts_with("processing_"))
        })
        .collect();
    assert_eq!(
        denoise_findings.len(),
        1,
        "одна находка шумодава — сбой на кадре {JUMP_AT_FRAME}: {denoise_findings:?}"
    );
    let burst = denoise_findings[0];
    assert_eq!(burst["kind"], "denoise_history_rejected_burst", "{burst}");
    assert_eq!(burst["seq"], seq_of(JUMP_AT_FRAME), "назван кадр сбоя: {burst}");
    assert_eq!(
        burst["sensor_ns"],
        sensor_ns_of(JUMP_AT_FRAME),
        "и его метка сенсора: {burst}"
    );
    let named_time = burst["file_time_s"].as_f64().expect("время файла названо");
    assert!(
        (named_time - stand.file_time_of_frame(JUMP_AT_FRAME)).abs() < 1.5e-6,
        "время файла в находке {named_time} равно времени пакета кадра по ffprobe {}",
        stand.file_time_of_frame(JUMP_AT_FRAME)
    );
    let text = burst["text"].as_str().expect("текст находки");
    assert!(text.contains("fallback_gyro"), "что сказала видеокарта: {text}");
    assert!(
        text.contains("folded"),
        "процессор сброса не объявлял, кадр сложен: {text}"
    );
}

#[test]
fn the_denoise_command_and_at_show_the_fault_frame_with_both_truths_and_the_tiles() {
    let Some(stand) = Stand::record() else { return };
    let journal = stand.journal();
    let jump_time = stand.file_time_arg(JUMP_AT_FRAME);

    // `denoise`: список провалов истории называет тот же кадр и то же время файла, что и пакет файла.
    let listing = tool::denoise(journal, true);
    assert_eq!(listing.exit_code, 0, "{}", listing.stdout);
    let denoise = listing.json();
    let bursts = denoise["history_bursts"]["list"].as_array().expect("список провалов");
    assert_eq!(bursts.len(), 1, "{bursts:?}");
    assert_eq!(bursts[0]["seq"], seq_of(JUMP_AT_FRAME));
    assert!(
        (bursts[0]["file_time_s"].as_f64().expect("время") - stand.file_time_of_frame(JUMP_AT_FRAME)).abs() < 1.5e-6
    );
    let rejected_at_fault = bursts[0]["rejected_share_first"].as_f64().expect("доля");
    assert!(
        rejected_at_fault > 0.8,
        "сдвиг всей сцены на 48 px отвергает почти всю историю: {rejected_at_fault}"
    );
    assert_eq!(
        bursts[0]["alignment"]["status"], "fallback_gyro",
        "видеокарта сдвиг не нашла"
    );
    assert_eq!(bursts[0]["cpu_outcome"], "folded", "а процессор о провале не знает");
    // Сброса памяти в записи нет вовсе, кроме первого кадра цепочки: сбой виден ТОЛЬКО как провал истории.
    assert_eq!(denoise["resets"]["counted"], 0, "{}", denoise["resets"]);
    let text = tool::denoise(journal, false);
    text.print("denoise");
    assert!(text.stdout.contains("история отвергнута"), "{}", text.stdout);

    // `at` на времени пакета кадра: раздел шумодава этого кадра.
    let png = stand.run.video_path.with_file_name("fault.png");
    let at = tool::at_file_time(journal, &jump_time, &stand.run.video_path, &png);
    assert_eq!(at.exit_code, 0, "{}", at.stdout);
    let located = at.json();
    assert_eq!(located["frame"]["seq"], seq_of(JUMP_AT_FRAME));
    assert!(
        png.metadata().is_ok_and(|meta| meta.len() > 0),
        "картинка этого кадра вынута из файла"
    );
    let section = &located["records"]["denoise"];
    assert_eq!(
        section["frame"]["outcome"], "folded",
        "запись процессора: кадр сложен, сброса нет"
    );
    assert_eq!(section["frame"]["policy"]["context"], "video_1080p");
    assert_eq!(
        section["frame"]["policy"]["layers"]["spatial"], "chroma_half3x3",
        "продуктовая цепочка 1080p60"
    );
    assert_eq!(
        section["align"]["record"]["status"], "fallback_gyro",
        "вердикт видеокарты"
    );
    assert_eq!(section["align"]["tiles"]["present"], true, "плитки есть: слой включён");
    assert_eq!(section["align"]["tiles"]["grid"], json!([6, 4]));
    let tile_statuses = section["align"]["tiles"]["status"].as_object().expect("статусы плиток");
    assert_eq!(
        tile_statuses.values().filter_map(Value::as_u64).sum::<u64>(),
        24,
        "все 24 плитки названы: {tile_statuses:?}"
    );
    assert!(
        !tile_statuses.contains_key("converged"),
        "на сдвиге, которого предсказание не знает, ни одна плитка не сошлась"
    );
    let stages: Vec<&str> = section["summaries"]
        .as_array()
        .expect("сводки")
        .iter()
        .filter_map(|digest| digest["stage"].as_str())
        .collect();
    for stage in ["denoise_hot", "denoise_temporal", "denoise_readout", "denoise_spatial"] {
        assert!(stages.contains(&stage), "сводка {stage} у кадра: {stages:?}");
    }
    let temporal = section["summaries"]
        .as_array()
        .expect("сводки")
        .iter()
        .find(|digest| digest["stage"] == "denoise_temporal")
        .expect("временной слой");
    assert!(
        temporal["derived"]["rejected_share"].as_f64().expect("доля") > 0.8,
        "сводка того же кадра: отвергнута почти вся история: {}",
        temporal["derived"]
    );
    assert_eq!(
        section["history_bursts"][0]["seq"],
        seq_of(JUMP_AT_FRAME),
        "`at` называет провал на своём кадре"
    );
    let at_text = tool::at_file_time_text(journal, &jump_time, &stand.run.video_path, &png);
    assert!(
        at_text.stdout.contains("провал истории: ЭТОТ кадр"),
        "{}",
        at_text.stdout
    );
    assert!(
        at_text.stdout.contains("сводка denoise_temporal/"),
        "{}",
        at_text.stdout
    );

    // Контроль: соседний кадр до сбоя — обычный (малая доля отказов из-за предмета, провала нет).
    let neighbour = tool::at_file_time(
        journal,
        &stand.file_time_arg(JUMP_AT_FRAME - 1),
        &stand.run.video_path,
        &png,
    )
    .json();
    assert_eq!(neighbour["records"]["denoise"]["history_bursts"], json!([]));
    let quiet = neighbour["records"]["denoise"]["summaries"]
        .as_array()
        .expect("сводки")
        .iter()
        .find(|digest| digest["stage"] == "denoise_temporal")
        .expect("временной слой")["derived"]["rejected_share"]
        .as_f64()
        .expect("доля");
    assert!(
        quiet < 0.1,
        "предмет в ~2 % кадра отвергает единицы процентов, а не провал: {quiet}"
    );
}

#[test]
fn the_plastic_view_flags_the_faint_patch_zones_and_not_the_background_and_shows_luma_cleaning_at_the_moving_object() {
    let Some(stand) = Stand::record() else { return };
    let journal = stand.journal();
    let number = SETTLED_PATCH_SEQ + 1;
    let time = stand.file_time_arg(number);

    // Где на выходе шумодава лежат заплатка и предмет: окно чтения и размер выхода кадра — из его записи `zoom_plan`.
    let png = stand.run.video_path.with_file_name("patch.png");
    let located = tool::at_file_time(journal, &time, &stand.run.video_path, &png).json();
    let plan = &located["records"]["processing"]["zoom_plan"];
    let (crop, cells) = (
        numbers(&plan["crop"], "crop"),
        numbers(&plan["output_cells"], "output_cells"),
    );
    assert_eq!(plan["kind"], "wide", "до зума идёт широкий план");
    let patch = cells_of_sensor_rect(&crop, &cells, scene::on_sensor(number, scene::PATCH_RECT));
    let mover = cells_of_sensor_rect(&crop, &cells, scene::on_sensor(number, scene::mover_rect(number)));

    let view = tool::zones_plastic_at_file_time(journal, &time);
    assert_eq!(view.exit_code, 0, "{}", view.stdout);
    let plastic = view.json();
    eprintln!("пластик кадра {}: помечено {}", SETTLED_PATCH_SEQ, plastic["flagged"]);
    assert_eq!(plastic["grid"], json!([8, 8]));
    let background = plastic["background_d2_median"].as_f64().expect("фон");
    assert!(
        (1.0..2.5).contains(&background),
        "фон: средний d2 принятых ячеек — собственный шум, он выше единицы: {background}"
    );
    let zones = plastic["zones"].as_array().expect("зоны");
    let (mut patch_zones, mut background_zones, mut mover_zones, mut cleaned_mover_zones) = (0, 0, 0, 0);
    for zone in zones {
        let rect = numbers(&zone["rect"], "rect");
        let (on_patch, on_mover) = (coverage_of_zone(&rect, patch), coverage_of_zone(&rect, mover));
        let flags: Vec<&str> = zone["flags"]
            .as_array()
            .expect("флаги")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let name = format!(
            "зона c{}r{} (заплатка {on_patch:.2}, предмет {on_mover:.2}): {zone}",
            zone["column"], zone["row"]
        );
        if on_patch >= 0.3 {
            patch_zones += 1;
            assert!(
                flags.contains(&"hidden_blending"),
                "заплатка помечена скрытым подмешиванием: {name}"
            );
            assert!(
                zone["refused_share"].as_f64().expect("отказы") <= 0.10,
                "история на заплатке ПРИНЯТА (отказы низки), это и есть скрытое подмешивание: {name}"
            );
            assert!(
                zone["d2_ratio_to_background"].as_f64().expect("отношение") >= 1.5,
                "{name}"
            );
        }
        if on_patch == 0.0 && on_mover == 0.0 {
            background_zones += 1;
            assert!(flags.is_empty(), "фон не помечен ничем: {name}");
        }
        if on_mover >= 0.4 {
            mover_zones += 1;
            assert!(
                !flags.contains(&"hidden_blending"),
                "предмет честно отвергается, это не скрытое подмешивание: {name}"
            );
            cleaned_mover_zones += i32::from(flags.contains(&"spatial_luma_cleaning"));
        }
    }
    assert!(
        patch_zones >= 5 && background_zones >= 30 && mover_zones >= 2,
        "{patch_zones} {background_zones} {mover_zones}"
    );
    assert_eq!(
        cleaned_mover_zones, mover_zones,
        "чистка яркости Smart Chroma видна на зонах предмета (свежие ячейки по краям движения)"
    );
    let hidden = plastic["flagged"]["hidden_blending"].as_array().expect("список").len();
    assert_eq!(hidden, 8, "ровно зоны заплатки: {}", plastic["flagged"]);
}

#[test]
fn a_zoom_plan_switch_shows_the_new_plan_and_crop_at_its_frame_and_the_memory_is_carried_not_reset() {
    let Some(stand) = Stand::record() else { return };
    let journal = stand.journal();
    // Кадр смены плана ищем в самом журнале (`zoom_plan_changed.seq`), а правдоподобие проверяем независимо: смена идёт не раньше
    // команды зума и после покоя зума (24 кадра).
    let lines: Vec<Value> = std::fs::read_to_string(journal)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str(line).expect("строка журнала — JSON"))
        .collect();
    let changes: Vec<&Value> = lines.iter().filter(|line| line["k"] == "zoom_plan_changed").collect();
    assert_eq!(changes.len(), 1, "план менялся один раз: {changes:?}");
    let switch_seq = changes[0]["seq"].as_i64().expect("кадр смены");
    let switch_number = switch_seq + 1;
    let zoom_command_number = i64::try_from(PRE_ROLL_FRAMES + ZOOM_AFTER_RECORDED_FRAME).expect("число") + 1;
    assert!(
        (zoom_command_number + 10..zoom_command_number + 40).contains(&switch_number),
        "смена плана после покоя зума: команда на кадре {zoom_command_number}, смена на {switch_number}"
    );

    let png = stand.run.video_path.with_file_name("zoom.png");
    let before = tool::at_file_time(
        journal,
        &stand.file_time_arg(switch_number - 1),
        &stand.run.video_path,
        &png,
    )
    .json();
    let after = tool::at_file_time(
        journal,
        &stand.file_time_arg(switch_number),
        &stand.run.video_path,
        &png,
    )
    .json();
    let (plan_before, plan_after) = (&before["records"]["processing"], &after["records"]["processing"]);
    assert_eq!(plan_before["zoom_plan"]["kind"], "wide");
    assert_eq!(plan_before["zoom_plan_changed"], json!([]), "на кадре до смены её нет");
    assert_eq!(
        plan_after["zoom_plan"]["kind"], "sharp",
        "новый кадр обработан чётким планом"
    );
    let changed = &plan_after["zoom_plan_changed"][0];
    assert_eq!(
        (changed["from"].as_str(), changed["to"].as_str()),
        (Some("wide"), Some("sharp"))
    );
    assert_eq!(changed["switches"], 1);
    let (crop_before, crop_after) = (
        numbers(&plan_before["zoom_plan"]["crop"], "crop"),
        numbers(&plan_after["zoom_plan"]["crop"], "crop"),
    );
    assert!(
        crop_after[2] * 1.5 < crop_before[2],
        "зум 2×: окно чтения на сенсоре заметно уже: {crop_before:?} -> {crop_after:?}"
    );
    // Память шумодава на этом кадре перенесена в новую сетку (не начата заново): кадр сложен, перенос сетки записан.
    let frame = &after["records"]["denoise"]["frame"];
    assert_eq!(frame["outcome"], "folded", "{frame}");
    assert_eq!(frame["fold"]["grid_carry"], true, "{frame}");
    assert_eq!(
        after["records"]["denoise"]["episodes"],
        json!([]),
        "сброса памяти на смене плана нет"
    );
}

#[test]
fn the_journal_counters_agree_with_the_old_diagnostics_taken_around_the_recording_and_a_corrupted_report_is_caught() {
    let Some(stand) = Stand::record() else { return };
    let journal = stand.journal();
    let section = stand.run.counters.denoiser_section();
    let report_path = stand.run.video_path.with_file_name("video_budget.json");
    std::fs::write(&report_path, json!({ "denoiser": section }).to_string()).expect("отчёт записан");
    let delta = &section["delta_until_stop"];
    // Окно не пустое и не нулевое: проверка не сводится к «0 = 0».
    assert_eq!(
        delta["frames_folded"], RECORDED_FRAMES as u64,
        "старые счётчики: каждый записанный кадр сложен"
    );
    assert_eq!(
        delta["frames_grid_carried"], 1,
        "смена плана зума перенесла память в новую сетку"
    );
    assert_eq!(delta["zoom_plan_switches"], 1);

    let summary = tool::summary_with_video_budget(journal, &report_path);
    assert_eq!(summary.exit_code, 0, "{}", summary.stdout);
    let denoise = &summary.json()["denoise"];
    let reconciliation = &denoise["reconciliation"];
    assert_eq!(reconciliation["verdict"], "ok", "{reconciliation}");
    let counters = reconciliation["counters"].as_array().expect("счётчики");
    assert_eq!(counters.len(), 10, "сверены все десять счётчиков: {counters:?}");
    for entry in counters {
        assert_eq!(entry["ok"], true, "{entry}");
        assert_eq!(
            entry["journal"], entry["report"],
            "в окне записи журнал и старый счётчик равны: {entry}"
        );
    }
    // Журнал начинается ДО первого кадра цепочки: события жизни цепочки (первый сброс, первый набор параметров) в нём есть, и их
    // абсолютные числа равны абсолютным показаниям старых счётчиков на момент остановки.
    for name in [
        "frames_restarted",
        "params_resolved",
        "frames_grid_carried",
        "zoom_plan_switches",
        "gpu_fallback_resets",
    ] {
        let entry = counters.iter().find(|entry| entry["counter"] == name).expect("счётчик");
        assert_eq!(entry["whole_journal"], entry["at_stop_absolute"], "{name}: {entry}");
    }
    let restarted = counters
        .iter()
        .find(|entry| entry["counter"] == "frames_restarted")
        .expect("счётчик");
    assert_eq!(restarted["whole_journal"], 1, "ровно один сброс — первый кадр цепочки");

    // Контроль от пустой проверки: отчёт, где сложенных кадров на десять больше, сверка называет расхождением.
    let mut corrupted = section.clone();
    corrupted["delta_until_stop"]["frames_folded"] = json!(RECORDED_FRAMES as u64 + 10);
    std::fs::write(&report_path, json!({ "denoiser": corrupted }).to_string()).expect("отчёт записан");
    let rejected = tool::summary_with_video_budget(journal, &report_path).json();
    assert_eq!(rejected["denoise"]["reconciliation"]["verdict"], "mismatch");
}

#[test]
fn a_pan_the_gyro_does_not_see_gives_gpu_resets_that_the_tool_reports_once_and_the_old_counters_confirm() {
    let Some(stand) = Stand::record_scene("denoise-pan", scene::fast_pan_scene, None) else {
        return;
    };
    let journal = stand.journal();
    let reconcile = tool::reconcile(journal, &stand.run.video_path, false);
    assert_eq!(reconcile.exit_code, 0, "{}", reconcile.stdout);

    // Первый сброс видеокарты не раньше начала панорамы: кадр `PAN_STARTS_AFTER_FRAME` ещё стоит, следующий уже сдвинут.
    let anomalies = tool::AnomalyReport::from_run(&tool::anomalies(journal, true));
    eprintln!("аномалии по видам: {}", anomalies.kinds_summary());
    let runs = anomalies.of_kind("denoise_gpu_fallback_run");
    assert_eq!(
        runs.len(),
        1,
        "серия сбросов на видеокарте названа одной находкой: {runs:?}"
    );
    let first_reset_seq = runs[0]["seq"].as_i64().expect("кадр сброса");
    assert!(
        (scene::PAN_STARTS_AFTER_FRAME..scene::PAN_STARTS_AFTER_FRAME + 10).contains(&(first_reset_seq + 1)),
        "сброс на кадре панорамы, а не раньше: seq {first_reset_seq}"
    );
    let packet = stand.packet_of_frame(first_reset_seq + 1);
    assert!(
        (runs[0]["file_time_s"].as_f64().expect("время файла") - packet.pts_us as f64 / 1e6).abs() < 1.5e-6,
        "время файла в находке — время пакета кадра сброса: {}",
        runs[0]
    );
    // Стенд ждёт видеокарту после каждого кадра (как телефон в 1080p60, где шаг короче периода кадра): вердикт кадра
    // собран раньше, чем отправлен следующий, поэтому слотов «в полёте» на сбросе нет и хвостов гонки конвейера тоже.
    // На телефоне в 4K60 хвосты бывают; как инструмент склеивает их в один эпизод, проверяет только
    // `scripts/tests/test_flight_recorder_denoise_anomalies.py` (стенд с опозданием вердикта — бэклог README).
    let run_text = runs[0]["text"].as_str().expect("текст");
    assert!(run_text.contains("видеокарта сбросила память"), "{run_text}");
    assert!(
        !run_text.contains("хвостовых вердиктов"),
        "на стенде с осевшей видеокартой хвостов гонки нет: {run_text}"
    );
    assert!(
        anomalies.of_kind("denoise_reset_unexplained").is_empty(),
        "сброс, названный серией, вторым разом необъяснённым не повторяется: {:?}",
        anomalies.of_kind("denoise_reset_unexplained")
    );
    assert_eq!(
        anomalies.of_kind("denoise_reset_run").len(),
        1,
        "частые сбросы — одна серия"
    );

    // Сводка и список эпизодов: сброс и его хвосты гонки конвейера — один эпизод, эхо процессора приписано ему.
    let denoise = tool::denoise(journal, true).json();
    let episodes: Vec<&Value> = denoise["resets"]["list"]
        .as_array()
        .expect("сбросы")
        .iter()
        .filter(|episode| episode["gpu"].is_object())
        .collect();
    assert!(
        episodes.len() >= 15,
        "панорама даёт десятки сбросов: {}",
        episodes.len()
    );
    let echoed = episodes
        .iter()
        .filter(|episode| episode["kind"] == "gpu_echoed")
        .count();
    assert!(
        echoed + 1 >= episodes.len(),
        "у каждого сброса, кроме, быть может, последнего на краю записи, есть эхо процессора: {echoed} из {}",
        episodes.len()
    );
    for episode in episodes.iter().filter(|episode| episode["kind"] == "gpu_echoed") {
        let delay = episode["delay_frames"].as_i64().expect("задержка");
        assert!(
            (1..=3).contains(&delay),
            "эхо приходит через 1-3 кадра (три слота совмещения): {episode}"
        );
        assert_eq!(episode["cpu"]["anchor_missing"], "gpu_fallback_reset", "{episode}");
    }

    // Старые счётчики: ненулевые и равные журналу в окне записи; сырой счётчик видеокарты считает и хвосты гонки конвейера.
    let section = stand.run.counters.denoiser_section();
    let report_path = stand.run.video_path.with_file_name("video_budget.json");
    std::fs::write(&report_path, json!({ "denoiser": section }).to_string()).expect("отчёт записан");
    let summary = tool::summary_with_video_budget(journal, &report_path).json();
    let reconciliation = &summary["denoise"]["reconciliation"];
    assert_eq!(reconciliation["verdict"], "ok", "{reconciliation}");
    let counter = |name: &str| -> &Value {
        reconciliation["counters"]
            .as_array()
            .expect("счётчики")
            .iter()
            .find(|entry| entry["counter"] == name)
            .expect("счётчик")
    };
    for name in [
        "gpu_fallback_resets",
        "frames_restarted",
        "frames_motion_unavailable",
        "frames_folded",
    ] {
        assert_eq!(
            counter(name)["journal"],
            counter(name)["report"],
            "{name}: {}",
            counter(name)
        );
    }
    // Нижняя граница — число эпизодов сброса (в каждом хотя бы один сброс видеокарты). Сырой счётчик считает ещё и
    // хвосты гонки конвейера; на стенде с осевшей видеокартой их нет, но граница остаётся общей для журнала с
    // хвостами. Точный состав счётчика проверяет сверка с эпизодами в конце теста.
    assert!(
        counter("gpu_fallback_resets")["report"].as_u64().expect("число") >= episodes.len() as u64,
        "сбросов видеокарты не меньше эпизодов ({}): {}",
        episodes.len(),
        counter("gpu_fallback_resets")
    );
    assert!(
        counter("frames_restarted")["report"].as_u64().expect("число") >= 15,
        "{}",
        counter("frames_restarted")
    );
    let raw_gpu_verdicts: u64 = episodes
        .iter()
        .map(|episode| {
            1 + episode["pipeline_follow_ups"]
                .as_array()
                .map_or(0, |list| list.len() as u64)
        })
        .sum();
    assert_eq!(
        summary["denoise"]["counters"]["whole_journal"]["gpu_fallback_resets"].as_u64(),
        Some(raw_gpu_verdicts),
        "эпизоды вместе с хвостами дают ровно сырой счётчик видеокарты"
    );
}
