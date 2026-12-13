//! Читающие методы шумодава для записи `denoise_frame` журнала (flight-recorder 04): сколько истории держит память,
//! какой предел накопления реально ушёл в шейдер и с каким весом перенесена память между сетками.
//!
//! Что доказываем: значения совпадают с тем, что делал шумодав на кадрах (рестарт, сложение, сброс, перенос, откат
//! отправки), а методы ничего не меняют сами.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop, ZoomFactor};
use denoise_model::TemporalParams;
use denoise_model::params::AccumulationLimit;
use denoise_vulkan::{CarriedFrames, DenoiseSummaryRequest};
use support::summary_rig::{RigConfig, SummaryRig, noisy_frame, product_preset};

const SENSOR: (u32, u32) = (128, 96);

fn frame(rig: &SummaryRig, seed: u64) -> Vec<u16> {
    let params = rig.params().clone();
    noisy_frame(SENSOR, &params, seed, |x, y| {
        0.2 + 0.0004 * x as f32 + 0.0003 * y as f32
    })
}

#[test]
fn frames_held_counts_history_since_the_memory_started_and_follows_reset_and_rollback() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    assert_eq!(rig.gpu.frames_held(), 0, "памяти ещё нет");
    let mut held = Vec::new();
    for seed in 0..4 {
        rig.step(&frame(&rig, seed), DenoiseSummaryRequest::Off);
        held.push(rig.gpu.frames_held());
    }
    assert_eq!(
        held,
        [1, 2, 3, 4],
        "первый кадр начинает память, каждый сложенный кадр добавляет один"
    );
    // Откат отправки возвращает прежнее значение (кадр не ушёл на GPU).
    let slot = rig
        .record_frame(&frame(&rig, 10), DenoiseSummaryRequest::Off, None)
        .unwrap();
    assert_eq!(rig.gpu.frames_held(), 5, "кадр записан — учтён");
    rig.gpu.note_frame_not_submitted();
    assert_eq!(rig.gpu.frames_held(), 4, "откат: кадра как будто не было");
    rig.gpu.collect_raw_slot(slot).unwrap();
    // Сброс памяти: истории нет до следующего кадра, который начинает память заново.
    rig.reset_memory();
    assert_eq!(rig.gpu.frames_held(), 0);
    rig.step(&frame(&rig, 11), DenoiseSummaryRequest::Off);
    assert_eq!(rig.gpu.frames_held(), 1);
    support::assert_no_validation_errors(&context);
}

#[test]
fn accumulation_limit_is_the_value_the_shader_gets_capped_by_what_the_count_map_can_encode() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    assert_eq!(
        rig.gpu.accumulation_limit_frames(),
        16.0,
        "продуктовый пресет: 16 кадров"
    );
    let preset_params = product_preset().temporal_params;
    for (requested, expected) in [(8.0, 8.0), (64.0, 64.0), (500.0, 64.0)] {
        rig.gpu.set_temporal_params(TemporalParams {
            limit: AccumulationLimit::new(requested).unwrap(),
            ..preset_params
        });
        assert_eq!(rig.gpu.accumulation_limit_frames(), expected, "ручка {requested}");
    }
    support::assert_no_validation_errors(&context);
}

#[test]
fn last_grid_carry_frames_reports_the_weight_of_the_carried_memory_only_on_the_carry_frame() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let mut rig = SummaryRig::new(&context, RigConfig::product(SENSOR));
    assert_eq!(rig.gpu.last_grid_carry_frames(), None, "кадров ещё не было");
    rig.carry_history_on_grid_change(3.0);
    rig.step(&frame(&rig, 0), DenoiseSummaryRequest::Off);
    rig.step(&frame(&rig, 1), DenoiseSummaryRequest::Off);
    assert_eq!(rig.gpu.last_grid_carry_frames(), None);
    assert!(!rig.gpu.last_was_grid_carry());
    rig.set_crop(&ViewfinderCrop::centered(
        CropAspect::SensorNative,
        ZoomFactor::new(1.25).unwrap(),
    ));
    rig.step(&frame(&rig, 2), DenoiseSummaryRequest::Off);
    assert_eq!(
        rig.gpu.last_grid_carry_frames(),
        CarriedFrames::new(3.0),
        "кадр смены сетки: вес переноса"
    );
    assert!(rig.gpu.last_was_grid_carry());
    // Откат отправки кадра СЛЕДУЮЩЕГО за переносом возвращает «перенос был»: прежнее значение, а не обнуление.
    let slot = rig
        .record_frame(&frame(&rig, 3), DenoiseSummaryRequest::Off, None)
        .unwrap();
    assert_eq!(
        rig.gpu.last_grid_carry_frames(),
        None,
        "обычное сложение — переноса нет"
    );
    rig.gpu.note_frame_not_submitted();
    assert_eq!(
        rig.gpu.last_grid_carry_frames(),
        CarriedFrames::new(3.0),
        "откат вернул состояние кадра переноса"
    );
    rig.gpu.collect_raw_slot(slot).unwrap();
    // Сброс памяти обнуляет и это.
    rig.reset_memory();
    assert_eq!(rig.gpu.last_grid_carry_frames(), None);
    support::assert_no_validation_errors(&context);
}
