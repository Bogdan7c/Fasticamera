//! Шов стадии над мозаикой на настоящем GPU (RADV, полная validation): цепочка V4 продукта со стадиями стенда.
//!
//! Итоги, которые проверяются:
//! * без стадии и с пустой стадией выход равен продуктовому `record` бит-в-бит;
//! * учебная ручка меняет мозаику (то, что читает Menon; видна на зелёных местах CFA) ровно по формуле, а набор по умолчанию возвращает прежнюю
//!   картинку;
//! * перемотка и смена потока сбрасывают память: первый кадр после сброса равен кадру без стадии;
//! * смена ручки не создаёт пайплайнов.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use gpu_vulkan::live_objects::LiveObjectKind;
use isp_vulkan::quality::{MosaicStage, MosaicStageSlot, StreamGeneration};
use lab_stages::stages::passthrough::STAGE as PASSTHROUGH;
use lab_stages::stages::teaching_echo::{HISTORY_WEIGHT, STAGE as ECHO};
use lab_stages::{MemoryReset, SettingsSet, StageActivity, StageChain, StageGpuSetup, StageMemoryState, StageRegistry};
use support::{V4Bench, assert_no_validation_errors, extent, frame, gpu_context_or_skip, green_sites};

fn chain(bench: &V4Bench) -> StageChain {
    StageChain::new(
        &StageGpuSetup {
            context: &bench.context,
            extent: extent(),
            frame_slots: 1,
        },
        &StageRegistry::builtin(),
    )
    .unwrap()
}

fn echo_set(weight: f64) -> SettingsSet {
    let mut set = SettingsSet::defaults(&StageRegistry::builtin());
    set.set_activity(ECHO.id, StageActivity::Enabled).unwrap();
    set.set_knob(ECHO.id, HISTORY_WEIGHT.id, weight).unwrap();
    set
}

/// Ожидаемая мозаика учебной стадии: `текущий + w · (память − текущий)`, по пикселю, в f32 (как шейдер).
fn echoed(current: &[f32], memory: &[f32], weight: f32) -> Vec<f32> {
    current
        .iter()
        .zip(memory)
        .map(|(now, before)| now + weight * (before - now))
        .collect()
}

fn max_abs_difference(left: &[f32], right: &[f32]) -> f32 {
    left.iter().zip(right).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

#[test]
fn empty_slot_and_passthrough_stage_equal_the_product_bit_for_bit() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let mut stages = chain(&bench);
    let raw = frame(3);
    let product = bench.run_product(&raw, 0);

    let empty = bench.run_with(&raw, StreamGeneration(1), 0, MosaicStageSlot::Empty);
    assert_eq!(empty.output, product.output, "пустой слот изменил картинку");

    let mut set = SettingsSet::defaults(&StageRegistry::builtin());
    set.set_activity(PASSTHROUGH.id, StageActivity::Enabled).unwrap();
    stages.apply(&set);
    assert!(stages.has_enabled_stages());
    let passthrough = bench.run_with(&raw, StreamGeneration(1), 0, stages.slot());
    stages.release_slot_after_fence(0).unwrap();
    assert_eq!(passthrough.output, product.output, "пустая стадия изменила картинку");
    assert_eq!(passthrough.green_plane, product.green_plane);
    // Набор «всё выключено» отдаёт пустой слот: цепочка без шва.
    stages.apply(&SettingsSet::defaults(&StageRegistry::builtin()));
    assert!(matches!(stages.slot(), MosaicStageSlot::Empty));
    assert_no_validation_errors(&context);
}

#[test]
fn teaching_knob_changes_the_mosaic_by_formula_and_defaults_restore_the_picture() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let mut stages = chain(&bench);
    let (first_raw, second_raw) = (frame(1), frame(2));
    let first_plain = bench.run_product(&first_raw, 0);
    let second_plain = bench.run_product(&second_raw, 1);
    assert_ne!(
        green_sites(&first_plain.green_plane),
        green_sites(&second_plain.green_plane),
        "кадры должны различаться"
    );

    let weight = 0.25_f32;
    stages.apply(&echo_set(f64::from(weight)));
    // Первый кадр начинает память: мозаика не меняется.
    let first = bench.run_with(&first_raw, StreamGeneration(1), 0, stages.slot());
    stages.release_slot_after_fence(0).unwrap();
    assert_eq!(
        first.green_plane, first_plain.green_plane,
        "первый кадр памяти должен пройти нетронутым"
    );
    assert_eq!(first.output, first_plain.output);
    // Второй кадр смешан с памятью ровно по формуле (допуск — одно округление fma на GPU). Вход Menon виден на
    // зелёных местах CFA: там плоскость после кадра равна мозаике, которую стадия отдала Menon.
    let second = bench.run_with(&second_raw, StreamGeneration(1), 1, stages.slot());
    stages.release_slot_after_fence(0).unwrap();
    let expected = echoed(&second_plain.green_plane, &first_plain.green_plane, weight);
    let error = max_abs_difference(&green_sites(&second.green_plane), &green_sites(&expected));
    assert!(error <= 1e-6, "мозаика ушла от формулы на {error}");
    assert_ne!(second.output, second_plain.output, "ручка должна менять картинку");
    assert!(matches!(
        stages.memory_states().iter().find(|(id, _)| *id == ECHO.id),
        Some((_, StageMemoryState::Holding { frames: 2 }))
    ));

    // Сброс набора к умолчаниям (стадии выключены) возвращает картинку продукта.
    stages.apply(&SettingsSet::defaults(&StageRegistry::builtin()));
    let restored = bench.run_with(&second_raw, StreamGeneration(1), 2, stages.slot());
    assert_eq!(restored.output, second_plain.output);
    assert_no_validation_errors(&context);
}

#[test]
fn zero_weight_is_the_identity_and_changing_a_knob_creates_no_pipelines() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let mut stages = chain(&bench);
    let (first_raw, second_raw) = (frame(5), frame(6));
    let second_plain = {
        bench.run_product(&first_raw, 0);
        bench.run_product(&second_raw, 1)
    };
    stages.apply(&echo_set(0.5));
    bench.run_with(&first_raw, StreamGeneration(1), 0, stages.slot());
    stages.release_slot_after_fence(0).unwrap();

    let pipelines_before = context.live_objects().count(LiveObjectKind::Pipeline);
    stages.apply(&echo_set(0.0));
    let zero = bench.run_with(&second_raw, StreamGeneration(1), 1, stages.slot());
    stages.release_slot_after_fence(0).unwrap();
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline),
        pipelines_before,
        "смена ручки создала пайплайн"
    );
    assert_eq!(
        zero.green_plane, second_plain.green_plane,
        "w = 0 должен быть тождеством бит-в-бит"
    );
    assert_eq!(zero.output, second_plain.output);
    assert_no_validation_errors(&context);
}

#[test]
fn seek_reenable_and_stream_change_restart_the_memory() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = V4Bench::new(&context);
    let mut stages = chain(&bench);
    let (first_raw, second_raw) = (frame(7), frame(8));
    let second_plain = {
        bench.run_product(&first_raw, 0);
        bench.run_product(&second_raw, 1)
    };
    let mut run_echo = |raw, stream, sequence, stages: &mut StageChain| {
        let run = bench.run_with(raw, StreamGeneration(stream), sequence, stages.slot());
        stages.release_slot_after_fence(0).unwrap();
        run
    };
    stages.apply(&echo_set(0.5));

    // Перемотка: память сброшена, кадр после неё равен кадру без стадии.
    run_echo(&first_raw, 1, 0, &mut stages);
    stages.reset_memory(MemoryReset::Seek);
    assert!(stages.memory_states().contains(&(ECHO.id, StageMemoryState::Empty)));
    let after_seek = run_echo(&second_raw, 1, 1, &mut stages);
    assert_eq!(
        after_seek.output, second_plain.output,
        "после перемотки подмешана старая память"
    );

    // Новое поколение потока: память чужая, начинается заново.
    run_echo(&first_raw, 1, 2, &mut stages);
    let new_stream = run_echo(&second_raw, 2, 0, &mut stages);
    assert_eq!(
        new_stream.output, second_plain.output,
        "память перешла через смену потока"
    );

    // Выключили и включили: память старше пропущенных кадров, начинается заново.
    run_echo(&first_raw, 2, 1, &mut stages);
    stages.apply(&SettingsSet::defaults(&StageRegistry::builtin()));
    stages.apply(&echo_set(0.5));
    let reenabled = run_echo(&second_raw, 2, 2, &mut stages);
    assert_eq!(
        reenabled.output, second_plain.output,
        "после повторного включения подмешана старая память"
    );
    assert_no_validation_errors(&context);
}
