//! Сквозные GPU-тесты единой настройки силы шумодава видоискателя (`Light / Standard / Strong`,
//! сессия 11 `denoise`, `DN124`) через `VulkanDisplayBackend` на RADV + VVL:
//! 1. Живое переключение `SetDenoiseStrength` меняет степень подавления шума без сброса
//!    накопленной памяти и без компиляции пайплайнов в кадре.
//! 2. В `ViewfinderDenoiseMode::Off` переключение силы не выделяет видеопамять.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в GPU-тестах падение и есть сигнал о провале"
)]

mod denoise_rig;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;

use render_loop::config::{DenoiseStrength, ViewfinderDenoiseAlignment, ViewfinderDenoiseMode};
use render_loop::viewfinder::{ViewfinderCommand, ViewfinderPreviewScale};

use denoise_rig::{DenoiseBench, FakeMotionSource, FrameSpec, OfferOptions, measure_patch_normalized, render_config};

const FLAT_X_FRAC: (f32, f32) = (0.45, 0.71);
const FLAT_Y_FRAC: (f32, f32) = (0.16, 0.46);
const DARK_X_FRAC: (f32, f32) = (0.09, 0.29);
const DARK_Y_FRAC: (f32, f32) = (0.66, 0.84);

#[test]
fn live_strength_switch_reduces_noise_monotonically_without_reset_or_pipeline_rebuild() {
    let motion = FakeMotionSource::new(true);
    let mut bench = match DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::Bilateral3x3,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        ),
        Some(Arc::clone(&motion)),
        true,
    ) {
        Some(b) => b,
        None => return,
    };

    // Прогреваем первые кадры, чтобы кэш вариантов пайплайна вышел на установившийся режим.
    bench.apply(ViewfinderCommand::SetDenoiseStrength(DenoiseStrength::Light));
    for seed in 1..=6_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            sensitivity_iso: Some(3200),
            ..OfferOptions::default()
        });
    }
    for _ in 0..3 {
        bench.present_recompose();
    }
    let after_light = bench.diag();
    assert_eq!(after_light.denoise.strength, DenoiseStrength::Light);
    assert_eq!(after_light.denoise.frames_restarted, 1);
    assert!(after_light.denoise.frames_folded >= 4, "{:?}", after_light.denoise);
    let created_after_warmup = after_light.pipeline_variants.created_in_frame;
    let light_img = bench.read_image();
    let light_flat = measure_patch_normalized(&light_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    let light_dark = measure_patch_normalized(&light_img, DARK_X_FRAC, DARK_Y_FRAC);

    // Переключаем силу: Light -> Standard -> Strong, сохраняя историю и не компилируя пайплайны.
    bench.apply(ViewfinderCommand::SetDenoiseStrength(DenoiseStrength::Standard));
    for seed in 7..=12_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            sensitivity_iso: Some(3200),
            ..OfferOptions::default()
        });
    }
    let after_standard = bench.diag();
    assert_eq!(after_standard.denoise.strength, DenoiseStrength::Standard);
    assert_eq!(
        after_standard.denoise.frames_restarted, after_light.denoise.frames_restarted,
        "смена силы не должна сбрасывать временную память: {:?}",
        after_standard.denoise
    );
    assert!(after_standard.denoise.last_reset_cause.is_none());
    assert_eq!(
        after_standard.pipeline_variants.created_in_frame, created_after_warmup,
        "смена силы не должна перекомпилировать шейдеры"
    );
    let std_img = bench.read_image();
    let std_flat = measure_patch_normalized(&std_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    let std_dark = measure_patch_normalized(&std_img, DARK_X_FRAC, DARK_Y_FRAC);

    bench.apply(ViewfinderCommand::SetDenoiseStrength(DenoiseStrength::Strong));
    for seed in 13..=18_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            sensitivity_iso: Some(3200),
            ..OfferOptions::default()
        });
    }
    let after_strong = bench.diag();
    assert_eq!(after_strong.denoise.strength, DenoiseStrength::Strong);
    assert_eq!(
        after_strong.denoise.frames_restarted, after_light.denoise.frames_restarted,
        "переключение в Strong не должно сбрасывать память: {:?}",
        after_strong.denoise
    );
    assert!(after_strong.denoise.last_reset_cause.is_none());
    assert_eq!(after_strong.pipeline_variants.created_in_frame, created_after_warmup);
    assert!(after_strong.denoise.frames_folded >= after_light.denoise.frames_folded + 10);

    let strong_img = bench.read_image();
    let strong_flat = measure_patch_normalized(&strong_img, FLAT_X_FRAC, FLAT_Y_FRAC);
    let strong_dark = measure_patch_normalized(&strong_img, DARK_X_FRAC, DARK_Y_FRAC);

    assert!(
        strong_flat.std_luma < std_flat.std_luma && std_flat.std_luma < light_flat.std_luma,
        "шум яркости обязан падать Light > Standard > Strong: light={}, std={}, strong={}",
        light_flat.std_luma,
        std_flat.std_luma,
        strong_flat.std_luma
    );
    assert!(
        strong_dark.mean_luma <= light_dark.mean_luma + 0.015
            && (strong_dark.mean_luma - std_dark.mean_luma).abs() < 0.015,
        "в тенях не должно быть сдвига яркости: light={}, std={}, strong={}",
        light_dark.mean_luma,
        std_dark.mean_luma,
        strong_dark.mean_luma
    );

    bench.finish();
}

#[test]
fn strength_switch_in_off_mode_allocates_zero_gpu_bytes() {
    let motion = FakeMotionSource::new(true);
    let mut bench = match DenoiseBench::start(
        &render_config(
            ViewfinderDenoiseMode::Off,
            ViewfinderDenoiseAlignment::GyroAndImage,
            ViewfinderPreviewScale::ScreenSize,
        ),
        Some(Arc::clone(&motion)),
        true,
    ) {
        Some(b) => b,
        None => return,
    };

    for (idx, strength) in [
        DenoiseStrength::Light,
        DenoiseStrength::Strong,
        DenoiseStrength::Standard,
    ]
    .into_iter()
    .enumerate()
    {
        bench.apply(ViewfinderCommand::SetDenoiseStrength(strength));
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed: (idx + 1) as u64,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
        let diag = bench.diag().denoise;
        assert_eq!(diag.strength, strength);
        assert_eq!(diag.denoise_gpu_bytes, 0, "при Off память шумодава должна быть 0");
        assert_eq!(diag.alignment_gpu_bytes, 0, "при Off память совмещения должна быть 0");
    }

    bench.finish();
}
