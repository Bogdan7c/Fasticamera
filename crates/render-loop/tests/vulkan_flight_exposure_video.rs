//! Слои `exposure` и `white` на видеопути (flight-recorder 05) на настоящем драйвере (RADV, headless): шаги видео идут
//! через видеоцепочку с автоэкспозицией, а журнал называет решения автоматики КАЖДОГО шага.
//!
//! Что доказывается:
//! * у каждого принятого шага видео есть `ae_frame` и `white_frame` с тем же ключом `seq` (и при окне упреждения
//!   стабилизатора, где кадр записывается позже, чем принят);
//! * плитки `ae_tiles` видеопути несут размер изображения ячеек плана: каждая ячейка посчитана ровно в одной плитке
//!   (иначе по `extent` зоны восстановились бы со сдвигом);
//! * замеры в журнале сходятся со счётчиком принятых замеров AE.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;
mod zoom_switch_rig;

use std::collections::BTreeSet;

use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalLayer, LayerSet};
use serde_json::Value;
use zoom_switch_rig::metering::metering_config_every_frame;
use zoom_switch_rig::{SceneNoise, ScenePattern, Stabilization, SwitchBench};

const FRAMES: usize = 40;

fn seqs_of(records: &[&Value]) -> BTreeSet<u64> {
    records
        .iter()
        .map(|record| record["seq"].as_u64().expect("seq"))
        .collect()
}

/// Прогон видеопути с AE и журналом слоёв `exposure` + `white`: файл и диагностика в конце.
fn play(
    stabilization: Stabilization,
    frames: usize,
    zoom_after: Option<(usize, f32)>,
) -> Option<(JournalFile, render_loop::viewfinder::ViewfinderDiagnostics, f64)> {
    let probe = JournalProbe::recording_with_layers(
        "exposure-video",
        LayerSet::empty().with(JournalLayer::Exposure).with(JournalLayer::White),
        8,
    );
    let mut rig = SwitchBench::start_scene_journaled(
        SceneNoise::Clean,
        ScenePattern::Textured,
        None,
        stabilization,
        Some(metering_config_every_frame()),
        probe.sink(),
    )?;
    match zoom_after {
        Some((before, ratio)) => {
            let _ = rig.frames_that_reached_output(before);
            rig.set_zoom(ratio);
            let _ = rig.frames_that_reached_output(frames - before);
        }
        None => {
            let _ = rig.frames_that_reached_output(frames);
        }
    }
    // Шаг чтения плана: пикселей сенсора на пиксель файла (больше 1 — план с уменьшением, area-box).
    let read_step = rig
        .bench
        .probe()
        .video_zoom_plan
        .expect("диагностика плана")
        .downscale_step;
    let diagnostics = rig.finish_reporting();
    Some((probe.finish(), diagnostics, read_step))
}

fn assert_every_step_has_the_automation_records(stabilization: Stabilization, zoom_after: Option<(usize, f32)>) {
    let Some((file, diagnostics, read_step)) = play(stabilization, FRAMES, zoom_after) else {
        return;
    };
    // Покрыты обе дороги переднего прохода: без зума план с уменьшением (area-box: делитель плитки — размер выхода
    // плана, он меньше поля), после зума 2× — чтение 1:1.
    if zoom_after.is_some() {
        assert!(
            (read_step - 1.0).abs() < 1e-9,
            "после зума 2× чтение 1:1, шаг {read_step}"
        );
    } else {
        assert!(read_step > 1.2, "без зума план с уменьшением, шаг {read_step}");
    }
    assert_eq!(file.records_lost, 0);
    let steps: Vec<&Value> = file
        .of_kind("video_step")
        .into_iter()
        .filter(|record| record["outcome"] == "submitted")
        .collect();
    assert!(steps.len() >= FRAMES / 2, "шагов видео: {}", steps.len());
    let (ae_frames, white_frames) = (file.of_kind("ae_frame"), file.of_kind("white_frame"));
    let (ae_seqs, white_seqs) = (seqs_of(&ae_frames), seqs_of(&white_frames));
    assert_eq!(ae_frames.len(), ae_seqs.len(), "по одной записи ae_frame на кадр");
    assert_eq!(
        white_frames.len(),
        white_seqs.len(),
        "по одной записи white_frame на кадр"
    );
    for step in &steps {
        let seq = step["seq"].as_u64().expect("seq шага");
        assert!(ae_seqs.contains(&seq), "у шага {seq} нет ae_frame");
        assert!(white_seqs.contains(&seq), "у шага {seq} нет white_frame");
    }
    // Расписание на видеопути: период 1 — статистика на каждом кадре.
    assert!(
        ae_frames.iter().all(|record| record["stats"]["verdict"] == "computed"),
        "при периоде 1 каждый кадр посчитан"
    );

    // Плитки: размер изображения ячеек, над которым считался замер, верен — суммы плиток дают все ячейки.
    let tiles: Vec<&Value> = file
        .of_kind("shader_summary")
        .into_iter()
        .filter(|record| record["stage"] == "ae_tiles")
        .collect();
    assert!(tiles.len() >= FRAMES / 2, "плиток видеопути: {}", tiles.len());
    let extents: BTreeSet<String> = tiles.iter().map(|record| record["extent"].to_string()).collect();
    if zoom_after.is_some() {
        assert!(
            extents.len() >= 2,
            "зум сменил план, а размер изображения ячеек остался прежним: {extents:?}"
        );
    }
    for record in tiles {
        let extent = record["extent"].as_array().expect("extent");
        let cells = extent[0].as_u64().expect("ширина") * extent[1].as_u64().expect("высота");
        let counted: u64 = ["used_cells", "saturated_cells"]
            .iter()
            .map(|field| {
                record["zones"][field]
                    .as_array()
                    .expect("зоны")
                    .iter()
                    .map(|value| value.as_u64().expect("число"))
                    .sum::<u64>()
            })
            .sum();
        assert_eq!(
            counted, cells,
            "кадр {}: ячеек в плитках и в extent {extent:?} разное число",
            record["seq"]
        );
        assert_eq!(record["grid"], serde_json::json!([32, 24]));
        assert!(
            seqs_of(&steps).contains(&record["seq"].as_u64().expect("seq")),
            "плитки чужого кадра"
        );
    }

    // Замеры: принятых в журнале столько же, сколько насчитал AE.
    let accepted = file
        .of_kind("ae_metering")
        .iter()
        .filter(|record| record["verdict"] == "accepted")
        .count() as u64;
    let counters = diagnostics.auto_exposure.expect("AE включён").counters;
    assert_eq!(accepted, counters.accepted);
    assert!(counters.accepted >= (FRAMES / 2) as u64, "{counters:?}");
}

#[test]
fn every_video_step_carries_the_automation_records_of_its_own_frame() {
    assert_every_step_has_the_automation_records(Stabilization::Off, None);
}

#[test]
fn the_same_holds_with_the_stabilizer_look_ahead_window_where_a_frame_is_recorded_later_than_it_arrives() {
    assert_every_step_has_the_automation_records(Stabilization::StandardWithStillGyro, None);
}

#[test]
fn the_tiles_stay_whole_when_a_zoom_switches_the_plan_and_the_statistics_cover_a_different_field() {
    // Зум 2× после покоя меняет план сетки: размер изображения ячеек другой, суммы плиток обязаны следовать за ним.
    assert_every_step_has_the_automation_records(Stabilization::Off, Some((15, 2.0)));
}
