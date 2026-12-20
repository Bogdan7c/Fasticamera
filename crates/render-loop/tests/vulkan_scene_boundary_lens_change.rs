//! Граница RAW-сцены, совпавшая со сменой камеры, в журнале шумодава (sim-04d, пункт 6).
//!
//! Перезапуск шумодава на первом кадре сцены вызвала СЦЕНА, а не переворот, даже если камера сменилась на том же кадре.
//! Раньше смена камеры затирала запрос и событие `denoise_reset` называло причиной `lens_changed`, хотя сцена
//! требовала чистого листа. Контроль: переворот без границы по-прежнему называется сменой объектива
//! (`vulkan_flight_processing.rs`).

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

use camera_contract::geometry::SensorOrientation;
use camera_contract::ids::LensFacing;
use camera_switch_rig::{BACK_2, StandCamera, SwitchBench};
use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalDesired, JournalLayer, LayerSet};
use lens_flip_rig::BACK_SIZE;
use render_loop::viewfinder::{SceneRequestId, VideoProbeCommand, VideoProbeCommandOutcome};

/// Фронтальная камера с сенсором того же размера, что у задней: шумодав не пересоздаётся от нового размера, и причину
/// перезапуска определяет только смена камеры (как в `vulkan_flight_processing.rs`).
const FRONT_SAME_SIZE: StandCamera = StandCamera {
    id: "1",
    size: BACK_SIZE,
    orientation: SensorOrientation::Degrees270,
    facing: LensFacing::Front,
};

/// Прогон: разогрев, переворот на фронталку; `with_boundary` — граница сцены поставлена ДО переворота на ближайший кадр.
fn flip_with_optional_boundary(with_boundary: bool, label: &str) -> Option<(JournalFile, u64)> {
    let desired = JournalDesired::enabled(
        LayerSet::empty()
            .with(JournalLayer::Denoise)
            .with(JournalLayer::Stabilization),
    );
    let probe = JournalProbe::recording_with(label, desired, JournalProbe::quick_config());
    let mut stand = SwitchBench::start(&probe, BACK_2, &[BACK_2, FRONT_SAME_SIZE])?;
    stand.ticks(8);
    // Кадры стенда нумеруются с единицы, а `sequence` указывает на следующий за ближайшим: ближайший кадр — `sequence - 1`.
    let boundary_sequence = u64::try_from(stand.bench.sequence - 1).expect("номер кадра");
    if with_boundary {
        let outcome = stand.bench.command(VideoProbeCommand::SceneBoundary {
            request: SceneRequestId(5),
            from_sequence: boundary_sequence,
        });
        assert!(
            matches!(outcome, VideoProbeCommandOutcome::SceneBoundaryArmed { .. }),
            "граница впереди потока взведена: {outcome:?}"
        );
    }
    // Камера меняется до первого кадра, который обработает шумодав после границы.
    stand.flip_to(FRONT_SAME_SIZE, 2);
    stand.ticks(6);
    Some((stand.finish(probe), boundary_sequence))
}

#[test]
fn a_scene_boundary_that_coincides_with_a_camera_change_is_named_scene_start_not_lens_changed() {
    let Some((file, boundary_sequence)) = flip_with_optional_boundary(true, "scene-and-flip") else {
        return;
    };
    let resets = file.events("denoise_reset");
    let causes: Vec<(u64, &str)> = resets
        .iter()
        .map(|event| {
            (
                event["seq"].as_u64().unwrap_or(0),
                event["cause"].as_str().unwrap_or("none"),
            )
        })
        .collect();
    let at_scene: Vec<&(u64, &str)> = causes.iter().filter(|(seq, _)| *seq >= boundary_sequence).collect();
    assert!(
        at_scene.iter().any(|(_, cause)| *cause == "scene_start"),
        "перезапуск на кадре сцены назван сценой: {causes:?}"
    );
    assert!(
        at_scene.iter().all(|(_, cause)| *cause != "lens_changed"),
        "сцена не должна называться сменой объектива: {causes:?}"
    );
}

#[test]
fn the_same_flip_without_a_boundary_is_still_a_lens_change() {
    let Some((file, boundary_sequence)) = flip_with_optional_boundary(false, "flip-only") else {
        return;
    };
    let causes: Vec<(u64, String)> = file
        .events("denoise_reset")
        .iter()
        .map(|event| {
            (
                event["seq"].as_u64().unwrap_or(0),
                event["cause"].as_str().unwrap_or("none").to_owned(),
            )
        })
        .collect();
    assert!(
        causes
            .iter()
            .any(|(seq, cause)| *seq >= boundary_sequence && cause == "lens_changed"),
        "переворот без границы — смена объектива: {causes:?}"
    );
    assert!(causes.iter().all(|(_, cause)| cause != "scene_start"));
}
