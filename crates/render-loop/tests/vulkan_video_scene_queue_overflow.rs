//! Кадры, вытесненные из очереди видоискателя без кодера, названы в журнале (sim-04d, пункт 2; sim-11 «время железа»).
//!
//! Кадр, который `camera_frame` назвал, не имеет права пропасть без следа: порт обязан знать, что телефон его не
//! обработал. Поэтому и в RAW-сцене, и вне неё (и вне записи) такой кадр получает `frame_lost{queue_overflow}` с номером
//! и меткой сенсора.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod camera_switch_rig;
mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use camera_switch_rig::{BACK_2, SwitchBench, event_sensor_marks, frames_without_fate, keys_of};
use render_loop::viewfinder::{SceneRequestId, VideoProbeCommand, VideoProbeCommandOutcome};

/// Кадров, пришедших пока рендер «стоит»: заведомо больше очереди видео (6).
const BURST_FRAMES: usize = 16;

/// Прогон: разогрев, (по желанию) граница сцены, всплеск кадров без рендера, несколько тиков. Отдаёт журнал.
fn overflow_burst(with_scene: bool, label: &str) -> Option<flight_journal_rig::JournalFile> {
    let probe = SwitchBench::journal_probe(label);
    let mut stand = SwitchBench::start(&probe, BACK_2, &[BACK_2])?;
    stand.ticks(8);
    if with_scene {
        let from_sequence = u64::try_from(stand.bench.sequence).expect("номер кадра");
        let outcome = stand.bench.command(VideoProbeCommand::SceneBoundary {
            request: SceneRequestId(3),
            from_sequence,
        });
        assert!(
            matches!(outcome, VideoProbeCommandOutcome::SceneBoundaryArmed { .. }),
            "граница впереди потока взведена: {outcome:?}"
        );
        // Кадры сцены доходят до шагов: сцена переходит в идущую.
        stand.ticks(3);
    }
    stand.camera_delivers_without_render(BURST_FRAMES);
    stand.ticks(4);
    Some(stand.finish(probe))
}

#[test]
fn frames_evicted_while_a_raw_scene_runs_without_an_encoder_are_named_losses() {
    let Some(file) = overflow_burst(true, "scene-overflow") else {
        return;
    };
    let overflow_marks = event_sensor_marks(&file, "frame_lost");
    assert!(
        file.events("frame_lost")
            .iter()
            .all(|record| record["reason"] == "queue_overflow"),
        "в сцене без кодера теряет кадры только очередь: {:?}",
        file.events("frame_lost")
    );
    assert_losses_name_real_frames(&file);
    let evicted = BURST_FRAMES - 6;
    assert!(
        overflow_marks.len() >= evicted,
        "из всплеска в {BURST_FRAMES} кадров очередь видео в 6 вытеснила не меньше {evicted}, названы: {}",
        overflow_marks.len()
    );
    // Названы кадры, которые камера реально отдала (метки есть среди `camera_frame`), и ни один из них шага не получил.
    let camera_marks: std::collections::BTreeSet<i64> =
        keys_of(&file, "camera_frame").iter().map(|key| key.1).collect();
    let stepped_marks: std::collections::BTreeSet<i64> = keys_of(&file, "video_step").iter().map(|key| key.1).collect();
    assert!(
        overflow_marks.is_subset(&camera_marks),
        "потеря названа по метке реального кадра"
    );
    assert!(
        overflow_marks.is_disjoint(&stepped_marks),
        "вытесненный кадр шага не получил"
    );
    assert_eq!(
        frames_without_fate(&file),
        Vec::<(u64, i64)>::new(),
        "в сцене у каждого кадра есть судьба: шаг или названная потеря"
    );
}

#[test]
fn the_same_burst_without_a_scene_and_without_recording_names_its_losses_too() {
    let Some(file) = overflow_burst(false, "no-scene-overflow") else {
        return;
    };
    let losses = file.events("frame_lost");
    assert!(
        losses.iter().all(|record| record["reason"] == "queue_overflow"),
        "кадры теряет только очередь: {losses:?}"
    );
    assert!(
        losses.len() >= BURST_FRAMES - 6,
        "из всплеска в {BURST_FRAMES} кадров очередь в 6 вытеснила не меньше {}, названы: {}",
        BURST_FRAMES - 6,
        losses.len()
    );
    assert_losses_name_real_frames(&file);
    assert_eq!(
        frames_without_fate(&file),
        Vec::<(u64, i64)>::new(),
        "и без сцены у каждого кадра есть судьба"
    );
}

/// Каждая потеря несёт номер и метку ОДНОГО кадра камеры, и ни один кадр не назван дважды.
fn assert_losses_name_real_frames(file: &flight_journal_rig::JournalFile) {
    let camera = keys_of(file, "camera_frame");
    let mut named = std::collections::BTreeSet::new();
    for record in file.events("frame_lost") {
        let key = (
            record["seq"].as_u64().expect("номер потерянного кадра"),
            record["sensor_ns"].as_i64().expect("метка потерянного кадра"),
        );
        assert!(camera.contains(&key), "такого кадра камера не отдавала: {record}");
        assert!(named.insert(key), "потеря записана дважды: {record}");
    }
}
