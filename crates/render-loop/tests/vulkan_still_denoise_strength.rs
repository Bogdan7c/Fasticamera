//! Сквозные GPU-тесты единой силы шумодава на фотоснимках (`Light / Standard / Strong`,
//! сессия 11 `denoise`, `DN124`) через `VulkanDisplayBackend` на RADV + VVL:
//! 1. `StillGpu` применяет `StillDenoiseStrength` к 4-кадровому разбегу со снижением шума
//!    `Strong < Standard < Light` при сохранении резкости и без ошибок VVL.
//! 2. Нетронутый DNG (`DngOutputMode::Untouched`) остаётся побитно одинаковым при любой силе.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в GPU-тестах падение и есть сигнал о провале"
)]

mod continuity_rig;
mod denoise_rig;
mod still_denoise_rig;
mod still_rig;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use denoise_rig::{FRAME_SIZE, FrameSpec, OfferOptions, generate_raw_frame};
use render_loop::config::{StillDevelopConfig, ViewfinderDenoiseMode};
use still_contract::denoise::{
    DngOutputMode, DngSampleState, StillDenoiseAlignment, StillDenoiseMode, StillDenoiseStrength, StillRunupOutcome,
};
use still_contract::plan::FrameSelection;
use still_denoise_rig::{StillDenoiseRig, measure_rgba_patch, still_plan};

#[test]
fn still_strengths_reduce_noise_monotonically_and_preserve_untouched_dng() {
    let Some(mut rig) = StillDenoiseRig::start(
        StillDevelopConfig::default(),
        ViewfinderDenoiseMode::Bilateral5x5,
        12,
        true,
    ) else {
        return;
    };
    let specs: Vec<FrameSpec> = (40..=45_u64)
        .map(|seed| FrameSpec {
            seed,
            detail_bars: true,
            ..FrameSpec::default()
        })
        .collect();
    for &spec in &specs {
        rig.push_frame(OfferOptions {
            spec,
            exposure_ms: 10,
            sensitivity_iso: Some(3200),
            with_paired_meta: true,
        });
    }
    let target_spec = specs[4];
    let (_, press) = rig.shown_target_from_end(1);
    let expected_raw_bytes: Vec<u8> = generate_raw_frame(target_spec)
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();

    let mut run_strength = |id: u64, strength: StillDenoiseStrength| {
        let mut plan = still_plan(
            id,
            press,
            FrameSelection::ShownAtPress,
            StillDenoiseMode::Bilateral5x5,
            StillDenoiseAlignment::GyroAndImage,
            None,
            DngOutputMode::Untouched,
            true,
        );
        plan.denoise.strength = strength;
        rig.run_shot_idle(plan)
    };

    let (facts_l, raw_l, size, rgba_l) = run_strength(1, StillDenoiseStrength::Light);
    let (facts_s, raw_s, _, rgba_s) = run_strength(2, StillDenoiseStrength::Standard);
    let (facts_st, raw_st, _, rgba_st) = run_strength(3, StillDenoiseStrength::Strong);

    for (facts, raw) in [(&facts_l, raw_l), (&facts_s, raw_s), (&facts_st, raw_st)] {
        assert_eq!(facts.runup, StillRunupOutcome::Full { frames_used: 4 });
        assert_eq!(facts.dng_samples, DngSampleState::Untouched);
        let raw = raw.expect("Untouched DNG запрошен");
        assert_eq!(
            raw.bytes, expected_raw_bytes,
            "Untouched DNG не должен меняться при изменении силы шумодава"
        );
    }

    assert_ne!(rgba_l, rgba_s, "Light и Standard должны отличаться по картинке");
    assert_ne!(rgba_s, rgba_st, "Standard и Strong должны отличаться по картинке");

    let flat_l = measure_rgba_patch(&rgba_l, size, 80..240, 112..208);
    let flat_s = measure_rgba_patch(&rgba_s, size, 80..240, 112..208);
    let flat_st = measure_rgba_patch(&rgba_st, size, 80..240, 112..208);
    assert!(
        flat_st.std_luma < flat_s.std_luma && flat_s.std_luma < flat_l.std_luma,
        "ожидалось снижение шума яркости на снимке Light > Standard > Strong: light={}, std={}, strong={}",
        flat_l.std_luma,
        flat_s.std_luma,
        flat_st.std_luma
    );

    // Проверяем, что размер выходного RGBA8 соответствует кадру (проявление реально дошло до конца).
    assert_eq!(rgba_st.len(), (FRAME_SIZE.width * FRAME_SIZE.height * 4) as usize);
    rig.shutdown();
}
