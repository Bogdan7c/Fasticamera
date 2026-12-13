//! Слой журнала `stabilization` не вмешивается в картинку: одна и та же запись с движением (рывок за запас) со слоем и
//! без него даёт побитово одинаковые кадры выхода цепочки (двойник шейдера искажения со сводкой считает ТЕ ЖЕ выражения).
//! Сравнение содержательное: во время рывка картинка меняется от кадра к кадру.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod motion_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use motion_rig::presets::{action_options, flick_scenario};
use motion_rig::{RunPlan, run};

#[test]
fn the_stabilization_layer_changes_no_pixel_of_the_chain_output_on_a_moving_scene() {
    use motion_rig::StabilizationLayer;
    let mut pictures_by_layer = Vec::new();
    for layer in [StabilizationLayer::Off, StabilizationLayer::On] {
        // Один и тот же сценарий (рывок и возврат смещения) и те же кадры; различие только в слое журнала.
        let mut plan = RunPlan::new("stab-motion-twin", flick_scenario(), action_options());
        plan.recorded_frames = 110;
        plan.capture_pictures = true;
        plan.stabilization_layer = layer;
        let Some(outcome) = run(plan) else {
            return;
        };
        let warps = outcome
            .file
            .of_kind("shader_summary")
            .into_iter()
            .filter(|record| record["stage"] == "video_warp")
            .count();
        match layer {
            StabilizationLayer::On => assert!(warps >= 100, "слой включён: сводки искажения есть ({warps})"),
            StabilizationLayer::Off => assert_eq!(warps, 0, "слой выключен: двойника шейдера и сводок нет"),
        }
        let stab_frames = outcome.file.of_kind("stab_frame").len();
        match layer {
            StabilizationLayer::On => assert!(stab_frames >= 100, "слой включён: записи кадров есть ({stab_frames})"),
            StabilizationLayer::Off => assert_eq!(stab_frames, 0, "слой выключен: записей стабилизации нет"),
        }
        pictures_by_layer.push(outcome.pictures);
    }
    let (without_layer, with_layer) = (&pictures_by_layer[0], &pictures_by_layer[1]);
    assert_eq!(without_layer.len(), 110);
    assert_eq!(without_layer.len(), with_layer.len(), "одно число кадров");
    for (plain, twin) in without_layer.iter().zip(with_layer) {
        assert_eq!(plain.rendered_frames, twin.rendered_frames);
        assert!(
            plain.picture.pixels == twin.picture.pixels,
            "картинка кадра {} со слоем стабилизации отличается от картинки без него",
            plain.rendered_frames
        );
    }
    // Сравнение не пустое: во время рывка картинка действительно меняется от кадра к кадру.
    let first = &without_layer[20].picture.pixels;
    let flicked = &without_layer
        .iter()
        .find(|captured| captured.rendered_frames == 71)
        .expect("кадр рывка")
        .picture
        .pixels;
    assert!(
        first != flicked,
        "кадр рывка отличается от спокойного: сравнение содержательное"
    );
}
