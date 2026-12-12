//! Сводка шейдера видео-хвоста в «чёрном ящике» на настоящем `VulkanDisplayBackend` (RADV, headless):
//! flight-recorder 01a, пакет R (поток рендера → журнал).
//!
//! Журнал здесь настоящий (`JournalService` пишет файл, тест разбирает строки), сенсор синтетический с известным
//! содержимым, цепочка полноразмерная `1280×720` (см. `flight_summary_rig`). Что доказывается (наблюдаемый итог):
//! * слой включён: на каждый шаг, дошедший до GPU, ровно одна `shader_summary` с теми же `seq`/`sensor_ns`, стадией
//!   `video_tail`, выбранной сеткой (4×4 и 16×16) и массивами зон нужной длины по всем семи полям;
//! * слой выключен (журнал включён): сводок нет, двойников шейдеров нет, пайплайнов столько же, сколько без журнала;
//! * известное содержимое: пересвеченный прямоугольник даёт `clipped_px` только в зонах под ним;
//! * привязка к кадру: сцены чередуются, и сводка каждого кадра описывает именно его сцену, в том числе когда слоты
//!   собираются с задержкой (всплеск кадров);
//! * картинка не меняется: пиксели выхода цепочки с включённым и выключенным слоем побитово равны;
//! * переполнение полосы сводок: шаги видео идут, основа цела, потеря посчитана в итоге и событием;
//! * слой включили при взведённой цепочке (вне записи): двойники строятся лениво, сводки идут со следующего шага.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod flight_journal_rig;
mod flight_summary_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::BTreeSet;

use flight_journal_rig::{JournalFile, JournalProbe};
use flight_summary_rig::{
    Geometry, Scene, SensorRect, Summary, SummaryStand, VIDEO_EXTENT, summaries_of_stage, unsigned,
};
use frame_journal::{JournalConfig, JournalDesired, JournalLayer, JournalSink, LayerSet};
use gpu_vulkan::live_objects::LiveObjectKind;
use viewfinder_rig::CellValues;

/// Имена семи полей хвоста (словарь `isp-vulkan`, здесь продублирован как внешний контракт записи).
const TAIL_FIELDS: [&str; 7] = [
    "clipped_px",
    "crushed_px",
    "over_range_px",
    "out_of_gamut_px",
    "luma_q1023_sum",
    "high_lut_weight_q255_sum",
    "edge_px",
];

fn zoom_layer() -> LayerSet {
    LayerSet::empty().with(JournalLayer::ProcessingZoom)
}

fn mid_grey() -> CellValues {
    CellValues {
        red: 300,
        green: 300,
        blue: 300,
    }
}

/// Насыщенный красный: красный канал выхода упирается в потолок (`clipped_px`), остальные — нет.
fn saturated_red() -> CellValues {
    CellValues {
        red: 1023,
        green: 64,
        blue: 64,
    }
}

/// Пайплайнов у близнецов уровней первого прохода шумодава (`FrontLevelsTwinSet::PIPELINE_COUNT` на режим выборки,
/// два режима): шумодав создаётся лениво, на первом кадре, и близнецы строятся вместе с ним.
const DENOISE_LEVELS_TWINS: usize = 12;
/// Левая половина сенсора по ширине.
const LEFT_HALF: SensorRect = SensorRect {
    x0: 0,
    y0: 0,
    x1: 960,
    y1: 1440,
};
/// Правая половина сенсора по ширине.
const RIGHT_HALF: SensorRect = SensorRect {
    x0: 960,
    y0: 0,
    x1: 1920,
    y1: 1440,
};

/// Сводки хвоста видеоцепочки (стадия `video_tail`); сводки уровней (`front_levels`) проверяет
/// `vulkan_flight_front_levels.rs`.
fn summaries(file: &JournalFile) -> Vec<Summary> {
    summaries_of_stage(file, "video_tail")
}

fn step_keys(file: &JournalFile, kind: &str) -> BTreeSet<(u64, i64)> {
    file.of_kind(kind)
        .into_iter()
        .map(|record| (unsigned(record, "seq"), JournalFile::int(record, "sensor_ns")))
        .collect()
}

fn pipelines_alive(stand: &SummaryStand) -> usize {
    stand.backend.context().live_objects().count(LiveObjectKind::Pipeline)
}

// ---- 1. каждый шаг — ровно одна сводка со своими ключами и выбранной сеткой ----

#[test]
fn every_step_that_reached_the_gpu_has_exactly_one_summary_with_its_keys_and_the_chosen_grid() {
    const FRAMES: usize = 8;
    for side in [4_u64, 16] {
        let probe = JournalProbe::recording_with_layers(
            "summary-every-step",
            zoom_layer(),
            u32::try_from(side).expect("сторона"),
        );
        let Some(mut stand) = SummaryStand::start(probe.sink(), vec![Scene::flat(mid_grey())], |_| 0) else {
            return;
        };
        stand.deliver_frames(FRAMES);
        stand.finish();
        let file = probe.finish();

        assert_eq!(file.records_lost, 0, "сторона {side}: журнал ничего не потерял");
        let steps = file.of_kind("video_step");
        assert_eq!(steps.len(), FRAMES, "сторона {side}: все кадры дошли до шагов");
        assert!(
            steps.iter().all(|step| step["outcome"] == "submitted"),
            "сторона {side}: все шаги приняты GPU"
        );
        let found = summaries(&file);
        assert_eq!(
            found.len(),
            steps.len(),
            "сторона {side}: по сводке на шаг, не больше и не меньше"
        );
        let summary_keys: BTreeSet<_> = found.iter().map(|summary| (summary.seq, summary.sensor_ns)).collect();
        assert_eq!(
            summary_keys.len(),
            found.len(),
            "сторона {side}: ключи сводок не повторяются"
        );
        assert_eq!(
            summary_keys,
            step_keys(&file, "video_step"),
            "сторона {side}: сводки описывают ровно кадры шагов"
        );
        for summary in &found {
            assert_eq!(summary.record["stage"], "video_tail");
            assert_eq!(summary.record["unit"], "px");
            assert_eq!(
                (summary.columns, summary.rows),
                (side, side),
                "сторона {side}: эффективная сетка равна выбранной (на 1280×720 групп хватает): {}",
                summary.record
            );
            assert_eq!(summary.extent, [1280, 720]);
            for field in TAIL_FIELDS {
                assert_eq!(
                    summary.field(field).len(),
                    usize::try_from(side * side).expect("зон"),
                    "сторона {side}: у поля `{field}` по числу в каждой зоне"
                );
            }
            // Содержимое осмысленно: яркость кадра посчитана (серый кадр не чёрный и не пустой).
            assert!(
                summary.field("luma_q1023_sum").iter().all(|&sum| sum > 0),
                "{}",
                summary.record
            );
        }
        // Слот в сводке — слот шага: тот же, что у `video_step` того же кадра.
        for summary in &found {
            let step = steps
                .iter()
                .find(|step| unsigned(step, "seq") == summary.seq)
                .expect("шаг кадра сводки");
            assert_eq!(unsigned(&summary.record, "slot"), unsigned(step, "slot"));
        }
    }
}

// ---- 2. слой выключен: ни сводок, ни двойников, ни лишних пайплайнов ----

#[test]
fn with_the_layer_off_there_are_no_summaries_no_twins_and_the_pipeline_count_is_unchanged() {
    const FRAMES: usize = 5;
    // Число пайплайнов у взведённой цепочки и после первых кадров (часть пайплайнов ISP строится лениво на кадре).
    let counts_of = |journal: JournalSink, expect_twins: bool| -> Option<(usize, usize)> {
        let mut stand = SummaryStand::start(journal, vec![Scene::flat(mid_grey())], |_| 0)?;
        assert_eq!(
            stand.backend.video_chain_has_tail_summary(),
            expect_twins,
            "двойники при взведении"
        );
        let at_arm = pipelines_alive(&stand);
        stand.deliver_frames(FRAMES);
        assert_eq!(
            stand.backend.video_chain_has_tail_summary(),
            expect_twins,
            "двойники после кадров"
        );
        let after_frames = pipelines_alive(&stand);
        stand.finish();
        Some((at_arm, after_frames))
    };
    // Эталон: журнала нет вовсе — сколько пайплайнов у взведённой цепочки «сегодня».
    let Some(without_journal) = counts_of(JournalSink::disabled(), false) else {
        return;
    };
    // Журнал включён, слой «Обработка и зум» выключен.
    let probe = JournalProbe::recording("summary-layer-off");
    let Some(layer_off) = counts_of(probe.sink(), false) else {
        return;
    };
    let file = probe.finish();
    assert!(file.of_kind("shader_summary").is_empty(), "слой выключен: сводок нет");
    assert_eq!(file.of_kind("video_step").len(), FRAMES, "а основа пишется как всегда");
    assert!(file.events("shader_summary_unavailable").is_empty());
    assert_eq!(
        layer_off, without_journal,
        "журнал с выключенным слоем не меняет число пайплайнов ни при взведении, ни после кадров"
    );

    // Слой включён: двойники построены при взведении (пайплайнов больше), дальше пайплайнов не прибавляется,
    // и размер сетки зон их число не меняет.
    let mut layer_on = Vec::new();
    for side in [4_u32, 16] {
        let probe = JournalProbe::recording_with_layers("summary-layer-on", zoom_layer(), side);
        let Some(counts) = counts_of(probe.sink(), true) else {
            return;
        };
        layer_on.push(counts);
        drop(probe.finish());
    }
    let twins_at_arm = layer_on[0].0 - layer_off.0;
    assert!(
        twins_at_arm > 0,
        "двойники добавляют пайплайны: {layer_on:?} против {layer_off:?}"
    );
    assert_eq!(
        layer_on[0].1 - layer_off.1,
        twins_at_arm + DENOISE_LEVELS_TWINS,
        "после кадров прибавляются только близнецы шумодава (он создаётся лениво, на первом кадре); дальше — ничего"
    );
    assert_eq!(layer_on[0], layer_on[1], "размер сетки зон число пайплайнов не меняет");
    println!(
        "pipelines (at arm / after frames): no journal {without_journal:?}, layer off {layer_off:?}, layer on {:?} (+{twins_at_arm})",
        layer_on[0]
    );
}

// ---- 3. известное содержимое ----

#[test]
fn an_over_exposed_rectangle_is_clipped_only_in_the_zones_under_it() {
    // Прямоугольник сенсора x 480..960, y 360..1080 → на выходе (кадр 16:9 берётся со строки 180 сенсора, масштаб 2/3)
    // x 320..640, y 120..600.
    let rect = SensorRect {
        x0: 480,
        y0: 360,
        x1: 960,
        y1: 1080,
    };
    let output_rect = [320_u64, 120, 640, 600];
    let probe = JournalProbe::recording_with_layers("summary-content", zoom_layer(), 16);
    let scenes = vec![Scene::with_patch(mid_grey(), rect, saturated_red())];
    let Some(mut stand) = SummaryStand::start(probe.sink(), scenes, |_| 0) else {
        return;
    };
    stand.deliver_frames(5);
    stand.finish();
    let file = probe.finish();

    let found = summaries(&file);
    assert_eq!(found.len(), 5);
    for summary in &found {
        let clipped = summary.field("clipped_px");
        let (mut inside, mut outside) = (0, 0);
        for row in 0..summary.rows {
            for column in 0..summary.columns {
                let zone = summary.zone_rect(column, row);
                let index = usize::try_from(row * summary.columns + column).expect("зона");
                let fully_inside = zone[0] >= output_rect[0]
                    && zone[1] >= output_rect[1]
                    && zone[2] <= output_rect[2]
                    && zone[3] <= output_rect[3];
                // Снаружи — с запасом в три пикселя: ореол демозаики у края пересвета в зону соседа не считается.
                let clear_of_it = zone[2] + 3 <= output_rect[0]
                    || zone[0] >= output_rect[2] + 3
                    || zone[3] + 3 <= output_rect[1]
                    || zone[1] >= output_rect[3] + 3;
                if fully_inside {
                    inside += 1;
                    assert_eq!(
                        clipped[index],
                        summary.zone_pixels(column, row),
                        "зона ({column},{row}) целиком под пересветом: все пиксели обрезаны"
                    );
                } else if clear_of_it {
                    outside += 1;
                    assert_eq!(clipped[index], 0, "зона ({column},{row}) вне пересвета: обрезанных нет");
                }
            }
        }
        assert!(inside >= 12, "под пересветом зон: {inside}");
        assert!(outside >= 100, "вне пересвета зон: {outside}");
    }
}

// ---- 4. сводка принадлежит своему кадру (в том числе при отложенном сборе слотов) ----

/// Чётные кадры — пересвет слева, нечётные — справа.
fn left_then_right(index: usize) -> usize {
    index % 2
}

/// Доля обрезанных пикселей в левой и правой половине выхода (по колонкам сетки).
fn clipped_left_and_right(summary: &Summary) -> (u64, u64) {
    let clipped = summary.field("clipped_px");
    let half = summary.columns / 2;
    let mut sums = (0, 0);
    for row in 0..summary.rows {
        for column in 0..summary.columns {
            let value = clipped[usize::try_from(row * summary.columns + column).expect("зона")];
            if column < half {
                sums.0 += value;
            } else {
                sums.1 += value;
            }
        }
    }
    sums
}

fn assert_each_summary_describes_its_own_scene(file: &JournalFile, frames: usize) {
    let found = summaries(file);
    assert_eq!(found.len(), frames, "по сводке на кадр");
    for summary in &found {
        let (left, right) = clipped_left_and_right(summary);
        let seq = usize::try_from(summary.seq).expect("seq");
        // Номер кадра журнала (`seq`) идёт с нуля, как и индекс кадра стенда.
        if left_then_right(seq) == 0 {
            assert!(
                left > 100_000 && right < 5_000,
                "кадр {seq}: пересвет слева, а сводка: {left}/{right}"
            );
        } else {
            assert!(
                right > 100_000 && left < 5_000,
                "кадр {seq}: пересвет справа, а сводка: {left}/{right}"
            );
        }
    }
}

fn alternating_scenes() -> Vec<Scene> {
    vec![
        Scene::with_patch(mid_grey(), LEFT_HALF, saturated_red()),
        Scene::with_patch(mid_grey(), RIGHT_HALF, saturated_red()),
    ]
}

#[test]
fn each_summary_describes_the_scene_of_its_own_frame_not_of_its_neighbour() {
    const FRAMES: usize = 10;
    let probe = JournalProbe::recording_with_layers("summary-binding", zoom_layer(), 4);
    let Some(mut stand) = SummaryStand::start(probe.sink(), alternating_scenes(), left_then_right) else {
        return;
    };
    stand.deliver_frames(FRAMES);
    stand.finish();
    let file = probe.finish();
    assert_each_summary_describes_its_own_scene(&file, FRAMES);
}

#[test]
fn summaries_collected_late_at_slot_reuse_still_map_to_their_own_frame() {
    const FRAMES: usize = 12;
    let probe = JournalProbe::recording_with_layers("summary-delayed", zoom_layer(), 4);
    let Some(mut stand) = SummaryStand::start(probe.sink(), alternating_scenes(), left_then_right) else {
        return;
    };
    // Всплеск: кадры приходят пачками, а слоты собираются только когда кольцо выдаёт их снова (а не после каждого).
    stand.deliver_burst(FRAMES / 2);
    stand.wake_until_idle();
    stand.deliver_burst(FRAMES / 2);
    stand.finish();
    let file = probe.finish();
    assert_each_summary_describes_its_own_scene(&file, FRAMES);
    assert_eq!(file.records_lost, 0);
}

// ---- 5. картинка не меняется ----

#[test]
fn the_picture_of_the_chain_is_bit_identical_with_the_layer_on_and_off() {
    const FRAMES: usize = 6;
    let mut pictures = Vec::new();
    for layer_on in [false, true] {
        let probe = if layer_on {
            JournalProbe::recording_with_layers("summary-picture-on", zoom_layer(), 8)
        } else {
            JournalProbe::recording("summary-picture-off")
        };
        let Some(mut stand) = SummaryStand::start(probe.sink(), alternating_scenes(), left_then_right) else {
            return;
        };
        stand.deliver_frames(FRAMES);
        let picture = stand
            .backend
            .read_video_output_image()
            .expect("выход цепочки читается")
            .expect("кадр записан");
        stand.finish();
        let file = probe.finish();
        assert_eq!(
            file.of_kind("shader_summary").len(),
            if layer_on { 2 * FRAMES } else { 0 },
            "слой {layer_on}: сводки (хвост и уровни) есть ровно когда слой включён"
        );
        pictures.push(picture);
    }
    assert_eq!(
        (pictures[0].width, pictures[0].height),
        (VIDEO_EXTENT.width, VIDEO_EXTENT.height)
    );
    assert!(
        pictures[0].pixels == pictures[1].pixels,
        "выход цепочки со сводкой отличается от выхода без неё"
    );
}

// ---- 6. переполнение полосы сводок ----

#[test]
fn an_overflowing_summary_lane_loses_summaries_but_never_steps_or_base_records() {
    const FRAMES: usize = 14;
    // Полоса на одну сводку и редкий разбор: пачка кадров гарантированно переполняет её.
    let config = JournalConfig {
        summary_queue_capacity: 1,
        drain_interval_ms: 400,
        flush_interval_ms: 400,
        ..JournalConfig::default()
    };
    let desired = JournalDesired::enabled(zoom_layer());
    let probe = JournalProbe::recording_with("summary-overflow", desired, config);
    let Some(mut stand) = SummaryStand::start(probe.sink(), vec![Scene::flat(mid_grey())], |_| 0) else {
        return;
    };
    stand.deliver_burst(FRAMES);
    stand.wake_until_idle();
    stand.finish();
    let file = probe.finish();

    assert_eq!(
        file.of_kind("video_step").len(),
        FRAMES,
        "шаги видео идут и пишутся, как бы ни была занята полоса сводок"
    );
    assert!(
        file.of_kind("video_step")
            .iter()
            .all(|step| step["outcome"] == "submitted"),
        "ни один шаг не сорван журналом"
    );
    // На кадр две сводки (хвост и уровни): они делят одну полосу.
    let wanted = 2 * FRAMES;
    let written = file.of_kind("shader_summary").len();
    assert!(written >= 1, "хоть одна сводка записана");
    assert!(
        written < wanted,
        "полоса на одну сводку переполнилась: записано {written} из {wanted}"
    );
    let lost_events: Vec<_> = file
        .events("journal_records_lost")
        .into_iter()
        .filter(|event| event["lane"] == "summary")
        .collect();
    let lost: u64 = lost_events.iter().map(|event| unsigned(event, "count")).sum();
    assert!(!lost_events.is_empty(), "потеря полосы сводок названа событием");
    assert_eq!(
        written as u64 + lost,
        wanted as u64,
        "записанные и потерянные сводки в сумме дают кадры: {written} + {lost}"
    );
    assert!(file.records_lost >= lost, "итог файла знает о потере сводок");
    assert_eq!(
        file.submits("queued").len(),
        FRAMES,
        "основа цела: каждая подача в кодер записана, полоса сводок её не вытеснила"
    );
}

// ---- 7. слой включили при взведённой цепочке ----

#[test]
fn a_layer_switched_on_while_armed_builds_the_twins_lazily_and_summaries_start_from_the_next_step() {
    const FRAMES_BEFORE: usize = 4;
    const FRAMES_AFTER: usize = 5;
    let config = JournalProbe::quick_config();
    let mut probe = JournalProbe::idle_with("summary-lazy", JournalDesired::enabled(LayerSet::empty()), config);
    let Some(mut stand) = SummaryStand::start(probe.sink(), vec![Scene::flat(mid_grey())], |_| 0) else {
        return;
    };
    stand.deliver_frames(FRAMES_BEFORE);
    let pipelines_before = pipelines_alive(&stand);
    assert!(
        !stand.backend.video_chain_has_tail_summary(),
        "слой выключен: двойников нет"
    );
    assert_eq!(pipelines_alive(&stand), pipelines_before);

    // Владелец включил слой, пока цепочка взведена (записи ещё нет): следующий шаг строит двойники и пишет сводку.
    probe.set_desired(JournalDesired::enabled(zoom_layer()));
    stand.deliver_frames(FRAMES_AFTER);
    assert!(
        stand.backend.video_chain_has_tail_summary(),
        "двойники построены лениво"
    );
    assert!(
        pipelines_alive(&stand) > pipelines_before,
        "лениво построенные двойники добавили пайплайны"
    );
    probe.begin_recording();
    stand.deliver_frames(2);
    stand.finish();
    let file = probe.finish();

    let found = summaries(&file);
    let seqs: BTreeSet<u64> = found.iter().map(|summary| summary.seq).collect();
    assert!(
        !seqs.contains(&0) && !seqs.contains(&1),
        "кадры до включения слоя сводок не имеют: {seqs:?}"
    );
    assert!(
        seqs.contains(&u64::try_from(FRAMES_BEFORE + FRAMES_AFTER + 1).expect("seq")),
        "кадры после включения (и в записи) — со сводками: {seqs:?}"
    );
    assert!(
        file.events("shader_summary_unavailable").is_empty(),
        "построение удалось: события нет"
    );
}

// ---- 8. сетка, которую защита суммы яркости отвергает: журнал не ломает шаг и картинку ----

#[test]
fn a_grid_too_coarse_for_the_frame_leaves_steps_and_picture_untouched_and_is_reported_once() {
    const FRAMES: usize = 5;
    let mut pictures = Vec::new();
    for layer_on in [false, true] {
        // Сетка 1×1 на 4K: зона в 8,3 млн пикселей, сумма яркости (до 1023 на пиксель) не помещается в 32 бита.
        let probe = if layer_on {
            JournalProbe::recording_with_layers("summary-too-coarse-on", zoom_layer(), 1)
        } else {
            JournalProbe::recording("summary-too-coarse-off")
        };
        let Some(mut stand) =
            SummaryStand::start_with_geometry(probe.sink(), vec![Scene::flat(mid_grey())], |_| 0, Geometry::UHD_4K)
        else {
            return;
        };
        stand.deliver_frames(FRAMES);
        assert!(
            !stand.backend.video_chain_has_tail_summary(),
            "слой {layer_on}: запрос отвергнут заранее, двойники не строились"
        );
        let picture = stand
            .backend
            .read_video_output_image()
            .expect("выход цепочки читается")
            .expect("кадр записан");
        stand.finish();
        let file = probe.finish();
        let steps = file.of_kind("video_step");
        assert_eq!(steps.len(), FRAMES, "слой {layer_on}: шаги идут");
        assert!(
            steps.iter().all(|step| step["outcome"] == "submitted"),
            "слой {layer_on}: ни один шаг не сорван сводкой: {steps:?}"
        );
        assert!(
            file.events("isp_record_failed").is_empty(),
            "слой {layer_on}: запись ISP не отказывала"
        );
        assert!(file.of_kind("shader_summary").is_empty(), "слой {layer_on}: сводок нет");
        let unavailable = file.events("shader_summary_unavailable");
        if layer_on {
            // По событию на стадию (хвост и уровни), раз за взвод каждое.
            let stages: BTreeSet<_> = unavailable.iter().filter_map(|event| event["stage"].as_str()).collect();
            assert_eq!(
                unavailable.len(),
                2,
                "причина названа один раз за взвод и стадию: {unavailable:?}"
            );
            assert_eq!(
                stages,
                BTreeSet::from(["front_levels", "video_tail"]),
                "{unavailable:?}"
            );
            assert!(
                unavailable.iter().all(|event| event["reason"] == "grid_too_coarse"),
                "{unavailable:?}"
            );
        } else {
            assert!(unavailable.is_empty(), "слой выключен: сообщать не о чем");
        }
        pictures.push(picture);
    }
    assert!(
        pictures[0].pixels == pictures[1].pixels,
        "картинка с отвергнутым запросом сводки равна картинке без слоя"
    );
}
