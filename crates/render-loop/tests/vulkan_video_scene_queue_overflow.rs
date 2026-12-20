//! Кадры, вытесненные из очереди видоискателя во время RAW-сцены без кодера, названы в журнале (sim-04d, пункт 2).
//!
//! Раньше вытеснение без кодера считалось только счётчиком «вне записи», а журнал молчал: кадр, который `camera_frame`
//! назвал, пропадал без следа, и сцену нельзя было свести «у каждого кадра есть судьба». Теперь в сцене такой кадр
//! получает `frame_lost{queue_overflow}` с меткой сенсора. Контроль: без сцены и без записи поведение прежнее.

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
fn the_same_burst_without_a_scene_and_without_recording_stays_a_counter_only() {
    let Some(file) = overflow_burst(false, "no-scene-overflow") else {
        return;
    };
    assert!(
        file.events("frame_lost").is_empty(),
        "вне сцены и вне записи вытеснение превью журнал не засоряет: {:?}",
        file.events("frame_lost")
    );
}
