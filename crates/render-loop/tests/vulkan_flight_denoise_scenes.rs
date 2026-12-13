//! Сводки стадий шумодава и плитки совмещения на сценах с ИЗВЕСТНЫМ движением (RADV, headless): flight-recorder 04,
//! пакет P4. Сводка должна называть то, что в кадре происходит на самом деле, а не просто присутствовать.
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * часть кадра едет — доля отвергнутых ячеек `denoise_temporal` высока ровно в зонах под ней и нулевая вдали;
//! * слабая «заплатка» сдвигается на долю пикселя за кадр — её НЕ отвергают («скрытое смешивание»): отвергнутых ячеек нет,
//!   а средний d2 принятых ячеек в зонах заплатки заметно выше, чем у фона (сравнение с фоном, а не с единицей);
//! * Smart Chroma чистит яркость ровно в «свежих» ячейках: `y_cleaned_cells` зоны == `n_lt3_cells` зоны пространственного
//!   прохода, а итог кадра равен `n_lt3_cells` стадии выдачи;
//! * резкий сдвиг сцены, которого гироскоп не видит, виден по правде GPU на СВОЁМ кадре (отвергнута большая часть ячеек,
//!   решатель не нашёл сдвиг) и шум выхода растёт на том же кадре, а процессор о нём не знает;
//! * плитки совмещения в `denoise_align` согласны с итогом решателя той же записи; слой выключен — плиток нет и памяти
//!   под их копию нет.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod denoise_stage_rig;
mod flight_journal_rig;
mod flight_summary_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;
mod zoom_switch_rig;

use denoise_stage_rig::{
    by_seq, cells_of_sensor_rect, coverage_of_zone, denoise_and_processing, denoise_only, plan_of, probe, scenes,
    total, zone_shares,
};
use flight_journal_rig::JournalFile;
use frame_journal::{JournalLayer, JournalSink, LayerSet};
use render_loop::viewfinder::ViewfinderDiagnostics;
use zoom_switch_rig::{FrameShot, SceneGenerator, SceneNoise, ScenePattern, Stabilization, SwitchBench};

/// Прогон сцены `generator` на `frames` кадров с журналом `layers` (`None` — без журнала): файл, счётчики, картинки.
fn play(
    generator: SceneGenerator,
    frames: usize,
    layers: Option<LayerSet>,
) -> Option<(Option<JournalFile>, ViewfinderDiagnostics, Vec<FrameShot>)> {
    let probe = layers.map(|layers| probe("denoise-scenes", layers, 4));
    let sink = probe.as_ref().map_or_else(JournalSink::disabled, |probe| probe.sink());
    let mut rig = SwitchBench::start_scene_journaled(
        SceneNoise::Noisy,
        ScenePattern::Generated(generator),
        None,
        Stabilization::Off,
        None,
        sink,
    )?;
    let shots = rig.frames(frames);
    let diagnostics = rig.finish_reporting();
    Some((probe.map(|probe| probe.finish()), diagnostics, shots))
}

// ---- b. часть кадра едет: отвергнутое ровно под ней ----

#[test]
fn the_rejected_share_of_the_temporal_summary_is_high_exactly_in_the_zones_of_the_moving_part() {
    const FRAMES: usize = 30;
    let Some((Some(file), diagnostics, _)) = play(scenes::moving_square, FRAMES, Some(denoise_and_processing())) else {
        return;
    };
    assert_eq!(file.records_lost, 0);
    assert_eq!(
        diagnostics.denoise.frames_folded,
        (FRAMES - 1) as u64,
        "сцена не сорвала память: движение предмета — внутри кадра"
    );
    let temporal = by_seq(&file, "denoise_temporal");
    let (mut covered_zones, mut far_zones) = (0, 0);
    // Первые кадры память ещё копится, последние — предмет ещё внутри кадра: берём устоявшиеся.
    for (seq, summary) in temporal.iter().filter(|(seq, _)| (9..=26).contains(*seq)) {
        let (crop, output_cells) = plan_of(&file, *seq);
        let part = cells_of_sensor_rect(crop, output_cells, scenes::mover_rect(*seq as i64 + 1));
        let shares = zone_shares(summary, "rejected_cells");
        for row in 0..summary.rows {
            for column in 0..summary.columns {
                let coverage = coverage_of_zone(summary.zone_rect(column, row), part);
                let share = shares[(row * summary.columns + column) as usize];
                if coverage >= 0.2 {
                    covered_zones += 1;
                    assert!(
                        share >= 0.5 * coverage && (share - coverage).abs() <= 0.12,
                        "кадр {seq}, зона ({column},{row}): под предметом {coverage:.2} зоны, отвергнуто {share:.2}"
                    );
                } else if coverage == 0.0 {
                    far_zones += 1;
                    assert!(
                        share <= 0.03,
                        "кадр {seq}, зона ({column},{row}) вдали от предмета: отвергнуто {share:.3}"
                    );
                }
            }
        }
    }
    assert!(
        covered_zones >= 18 * 2 - 6,
        "зон под предметом проверено: {covered_zones}"
    );
    assert!(far_zones >= 18 * 8, "зон вдали проверено: {far_zones}");
}

// ---- c. скрытое смешивание ----

#[test]
fn a_faint_patch_shifting_by_a_fraction_of_a_pixel_is_blended_not_rejected_and_its_d2_stands_above_the_background() {
    const FRAMES: usize = 40;
    let Some((Some(file), _, _)) = play(scenes::hidden_blend_patch, FRAMES, Some(denoise_and_processing())) else {
        return;
    };
    assert_eq!(file.records_lost, 0);
    let (mut patch_d2, mut background_d2) = (Vec::new(), Vec::new());
    let (mut patch_rejected_cells, mut patch_cells) = (0_u64, 0_u64);
    for (seq, summary) in by_seq(&file, "denoise_temporal").iter().filter(|(seq, _)| **seq >= 9) {
        let (crop, output_cells) = plan_of(&file, *seq);
        let patch = cells_of_sensor_rect(crop, output_cells, scenes::PATCH_RECT);
        let accepted = summary.field("accepted_d2_q64_sum");
        let trusted: Vec<u64> = summary
            .field("full_trust_cells")
            .iter()
            .zip(summary.field("partial_trust_cells"))
            .map(|(full, partial)| full + partial)
            .collect();
        let rejected = summary.field("rejected_cells");
        for row in 0..summary.rows {
            for column in 0..summary.columns {
                let zone = (row * summary.columns + column) as usize;
                // Средний d2 принятых ячеек: сумма / (64 × принятые ячейки), а не на все ячейки зоны.
                let mean_d2 = accepted[zone] as f64 / (64.0 * trusted[zone].max(1) as f64);
                let coverage = coverage_of_zone(summary.zone_rect(column, row), patch);
                if coverage >= 0.35 {
                    patch_d2.push(mean_d2);
                    patch_rejected_cells += rejected[zone];
                    patch_cells += summary.zone_pixels(column, row);
                } else if coverage == 0.0 {
                    background_d2.push(mean_d2);
                }
            }
        }
    }
    assert!(
        patch_d2.len() >= 31 * 2 && background_d2.len() >= 31 * 10,
        "{} {}",
        patch_d2.len(),
        background_d2.len()
    );
    let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
    let (patch, background) = (mean(&patch_d2), mean(&background_d2));
    assert!(
        (1.0..2.5).contains(&background),
        "фон: средний d2 принятых ячеек — собственный шум фона, он выше единицы (память несёт свой шум): {background:.2}"
    );
    assert!(
        patch >= 1.5 * background,
        "заплатка, которая едет на долю пикселя, видна по d2 принятых ячеек: {patch:.2} против фона {background:.2}"
    );
    let rejected_share = patch_rejected_cells as f64 / patch_cells as f64;
    assert!(
        rejected_share < 0.005,
        "слабая заплатка НЕ отвергается (это и есть скрытое смешивание): отвергнуто {patch_rejected_cells} из {patch_cells} ячеек"
    );
}

// ---- d. Smart Chroma ----

#[test]
fn smart_chroma_cleans_luma_exactly_in_the_fresh_cells_that_the_readout_counts_as_short_history() {
    const FRAMES: usize = 30;
    let Some((Some(file), _, _)) = play(scenes::moving_square, FRAMES, Some(denoise_and_processing())) else {
        return;
    };
    assert_eq!(file.records_lost, 0);
    let spatial = by_seq(&file, "denoise_spatial");
    let readout = by_seq(&file, "denoise_readout");
    assert_eq!(spatial.len(), FRAMES);
    for (seq, summary) in &spatial {
        assert_eq!(
            summary.record["variant"], "chroma_half_3x3",
            "продуктовая цепочка 1080p: Smart Chroma"
        );
        // Яркость чистится в «свежих» ячейках и только в них: зона за зоной одно и то же множество.
        assert_eq!(
            summary.field("y_cleaned_cells"),
            summary.field("n_lt3_cells"),
            "кадр {seq}: Smart Chroma чистит яркость ровно в ячейках с накоплением меньше трёх кадров"
        );
        // Стадия выдачи считает те же ячейки (сетки зон у стадий разные: группа выдачи 32×2, группы прохода 16×16 —
        // сравнивать можно итоги кадра).
        assert_eq!(
            total(summary, "n_lt3_cells"),
            total(&readout[seq], "n_lt3_cells"),
            "кадр {seq}: итог кадра у выдачи и у пространственного прохода один"
        );
    }
    let cleaned = |seq: u64| total(&spatial[&seq], "y_cleaned_cells");
    let frame_cells = spatial[&0].extent[0] * spatial[&0].extent[1];
    assert_eq!(cleaned(0), frame_cells, "на первом кадре вся картинка свежая");
    assert!(
        cleaned(20) * 5 < frame_cells,
        "потом свежа лишь область движения предмета и редкие ячейки: {} из {frame_cells}",
        cleaned(20)
    );
    // Свежие ячейки позже — под едущим предметом: в зонах далеко от него их почти нет.
    let (crop, output_cells) = plan_of(&file, 20);
    let part = cells_of_sensor_rect(crop, output_cells, scenes::mover_rect(21));
    let summary = &spatial[&20];
    let fresh_share = zone_shares(summary, "y_cleaned_cells");
    for row in 0..summary.rows {
        for column in 0..summary.columns {
            let coverage = coverage_of_zone(summary.zone_rect(column, row), part);
            let share = fresh_share[(row * summary.columns + column) as usize];
            if coverage == 0.0 {
                assert!(
                    share <= 0.10,
                    "зона ({column},{row}) вдали от предмета: свежих ячеек {share:.3}"
                );
            } else if coverage >= 0.3 {
                assert!(
                    share >= 0.15,
                    "зона ({column},{row}) под предметом: свежих ячеек {share:.3}"
                );
            }
        }
    }
}

// ---- e. резкий сдвиг ----

/// Среднеквадратичная ошибка выхода против эталона без шума на кадре `index` (шум выхода: эталон тот же, что цепочка
/// выдала бы, если бы шум был подавлен полностью).
fn output_noise(noisy: &[FrameShot], clean: &[FrameShot], index: usize) -> f64 {
    zoom_switch_rig::rms_error(&noisy[index].image, &clean[index].image)
}

#[test]
fn an_unseen_abrupt_shift_is_named_by_the_gpu_on_its_own_frame_and_the_output_noise_rises_on_that_same_frame() {
    const FRAMES: usize = 24;
    // Кадр прыжка: номер кадра камеры `JUMP_AT_FRAME` (с единицы) — это `seq = JUMP_AT_FRAME - 1`.
    let jump_seq = (scenes::JUMP_AT_FRAME - 1) as u64;
    let (Some((Some(file), diagnostics, noisy)), Some((_, _, clean))) = (
        play(scenes::abrupt_shift, FRAMES, Some(denoise_and_processing())),
        play(scenes::abrupt_shift_clean, FRAMES, None),
    ) else {
        return;
    };
    assert_eq!(file.records_lost, 0);

    // Правда GPU: на кадре прыжка отвергнута большая часть ячеек, до и после — почти ни одной.
    let temporal = by_seq(&file, "denoise_temporal");
    let rejected_share = |seq: u64| {
        let summary = &temporal[&seq];
        total(summary, "rejected_cells") as f64 / (summary.extent[0] * summary.extent[1]) as f64
    };
    let first_mass_rejection = temporal.keys().copied().find(|seq| rejected_share(*seq) > 0.3);
    assert_eq!(
        first_mass_rejection,
        Some(jump_seq),
        "кадр прыжка находится по данным GPU: первый, где отвергнута большая часть ячеек"
    );
    for seq in (jump_seq - 4)..jump_seq {
        assert!(
            rejected_share(seq) < 0.01,
            "до прыжка, кадр {seq}: {:.3}",
            rejected_share(seq)
        );
    }
    assert!(rejected_share(jump_seq + 1) < 0.01, "после прыжка память уже новая");

    // Решатель на GPU тоже не нашёл сдвиг на этом кадре (до него согласных плиток хватало), а процессор о прыжке не знает.
    let align_of = |seq: u64| denoise_stage_rig::record_of(&file, "denoise_align", seq);
    let enough = |align: &serde_json::Value| align["inlier_tiles"].as_u64() >= align["required_inliers"].as_u64();
    for seq in (jump_seq - 3)..jump_seq {
        assert!(
            enough(align_of(seq)) && align_of(seq)["status"] == "applied_image_fit",
            "до прыжка решатель находит сдвиг: {}",
            align_of(seq)
        );
    }
    let at_jump = align_of(jump_seq);
    assert!(
        !enough(at_jump),
        "на кадре прыжка согласных плиток не хватает: {at_jump}"
    );
    assert_ne!(at_jump["status"], "applied_image_fit", "{at_jump}");
    let cpu = denoise_stage_rig::record_of(&file, "denoise_frame", jump_seq);
    assert_eq!(
        cpu["outcome"], "folded",
        "процессор складывал кадр как обычно: прыжка гироскоп не видел, правда о нём — только у GPU"
    );
    assert_eq!(
        diagnostics.denoise.frames_restarted, 1,
        "эха-перезапуска процессора нет, память началась лишь на первом кадре"
    );

    // Шум выхода виден на ТОМ ЖЕ кадре: до прыжка копится вниз, на кадре прыжка скачок.
    let before = output_noise(&noisy, &clean, jump_seq as usize - 1);
    let at = output_noise(&noisy, &clean, jump_seq as usize);
    assert!(before < 0.003, "до прыжка память накоплена: {before:.5}");
    assert!(
        at > 3.0 * before,
        "шум выхода на кадре прыжка {at:.5} против {before:.5} кадром раньше"
    );
}

// ---- f. плитки совмещения ----

/// Плитки записи `denoise_align` как `(статус, смещение x, смещение y)`.
fn tiles_of(align: &serde_json::Value) -> Vec<(String, f64, f64)> {
    align["tiles"]
        .as_array()
        .unwrap_or_else(|| panic!("в записи нет плиток: {align}"))
        .iter()
        .map(|tile| {
            (
                tile["status"].as_str().expect("статус").to_owned(),
                tile["offset_px"][0].as_f64().expect("x"),
                tile["offset_px"][1].as_f64().expect("y"),
            )
        })
        .collect()
}

#[test]
fn the_tiles_of_denoise_align_agree_with_the_solver_verdict_of_the_same_record() {
    const FRAMES: usize = 28;
    let Some((Some(file), _, _)) = play(scenes::moving_square, FRAMES, Some(denoise_only())) else {
        return;
    };
    assert_eq!(file.records_lost, 0);
    let aligns = file.of_kind("denoise_align");
    assert!(
        aligns.len() >= FRAMES - 3,
        "запись совмещения почти на каждый кадр: {}",
        aligns.len()
    );
    let mut with_converged = 0;
    for align in &aligns {
        assert_eq!(align["tile_grid"], serde_json::json!([6, 4]));
        let tiles = tiles_of(align);
        assert_eq!(tiles.len(), 24, "плитки записи: вся сетка 6×4: {align}");
        let converged = tiles.iter().filter(|(status, ..)| status == "converged").count() as u64;
        // Решатель считает пригодными ровно сошедшиеся плитки (тот же счёт, что у выходного теста решателя).
        assert_eq!(
            align["usable_tiles"].as_u64(),
            Some(converged),
            "сошедшихся плиток столько, сколько решатель счёл пригодными: {align}"
        );
        assert!(
            align["inlier_tiles"].as_u64() <= align["usable_tiles"].as_u64(),
            "согласные — подмножество пригодных: {align}"
        );
        if converged > 0 {
            with_converged += 1;
        }
        // Статичный фон при верном неподвижном гироскопе: решение «по картинке» принято, а БОЛЬШИНСТВО сошедшихся плиток
        // (фон; плитки под едущим предметом — исключение) лежит у предсказания: добавка — доли пикселя.
        if align["status"] == "applied_image_fit" {
            let near_prediction = tiles
                .iter()
                .filter(|(status, x, y)| status == "converged" && x.abs() < 1.0 && y.abs() < 1.0)
                .count() as u64;
            assert!(near_prediction * 4 >= converged * 3, "плитки фона сдвинуты: {align}");
            assert!(
                align["residual_px"].as_f64().is_some_and(|residual| residual < 1.0),
                "{align}"
            );
        }
    }
    assert!(
        with_converged >= FRAMES - 4,
        "на текстурной сцене плитки сходятся: {with_converged}"
    );
    // Предмет проехал через плитки: статусы не одинаковы на всём прогоне (иначе сверка пуста).
    let statuses: std::collections::BTreeSet<String> = aligns
        .iter()
        .flat_map(|align| tiles_of(align).into_iter().map(|(status, ..)| status))
        .collect();
    assert!(statuses.len() >= 2, "разные статусы плиток на прогоне: {statuses:?}");
}

#[test]
fn with_the_denoise_layer_off_there_are_no_tiles_and_no_memory_for_their_copy() {
    const FRAMES: usize = 14;
    let (
        Some((Some(on), on_diagnostics, _)),
        Some((Some(neighbour), off_diagnostics, _)),
        Some((_, plain_diagnostics, _)),
    ) = (
        play(scenes::moving_square, FRAMES, Some(denoise_only())),
        play(
            scenes::moving_square,
            FRAMES,
            Some(LayerSet::empty().with(JournalLayer::ProcessingZoom)),
        ),
        play(scenes::moving_square, FRAMES, None),
    )
    else {
        return;
    };
    assert!(
        on.of_kind("denoise_align")
            .iter()
            .all(|align| align.get("tiles").is_some()),
        "слой включён — у каждой записи совмещения есть плитки"
    );
    assert!(
        neighbour.of_kind("denoise_align").is_empty(),
        "слой выключен — записей совмещения нет"
    );
    assert_eq!(
        off_diagnostics.denoise.alignment_gpu_bytes, plain_diagnostics.denoise.alignment_gpu_bytes,
        "слой выключен — память совмещения такая же, как без журнала"
    );
    // E10: и со слоем память совмещения в диагностике та же — буферы копии плиток журнала в неё не входят.
    assert_eq!(
        on_diagnostics.denoise.alignment_gpu_bytes, plain_diagnostics.denoise.alignment_gpu_bytes,
        "слой включён — диагностика памяти совмещения от журнала не зависит"
    );
    // Контроль, что сравнение не пусто: плитки при включённом слое действительно снимались.
    let aligns_with_tiles = on
        .of_kind("denoise_align")
        .iter()
        .filter(|align| {
            align
                .get("tiles")
                .and_then(|tiles| tiles.as_array())
                .is_some_and(|tiles| !tiles.is_empty())
        })
        .count();
    assert!(aligns_with_tiles > 0, "слой включён — плитки сняты, буферы копии были");
}
