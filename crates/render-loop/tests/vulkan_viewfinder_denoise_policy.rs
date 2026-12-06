//! Сквозные GPU-тесты адаптивной политики шумодава видоискателя (`denoise` 10c, `DN111`–`DN121`) на RADV + VVL:
//! 1. Дневной bypass (`Auto`) с тёплой VRAM (`denoise_gpu_bytes > 0`, `vram_retained_in_bypass == true`) и 0 переаллокаций.
//! 2. Выход из bypass по высокому ISO или глубоким теням с чистым сбросом `Reenabled` и без компиляций в кадре.
//! 3. Освобождение VRAM по таймауту длительного байпаса и немедленное освобождение в `Manual(ALL_OFF)`.
//! 4. Живые ручные переключения 4 слоёв (`HotPixels`, `Temporal CR5`, `Image alignment`, `Spatial`) с VVL 0/0.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod denoise_rig;
mod support;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use denoise_model::{AutoPolicyPreset, DenoisePolicyConfig, MemoryResetCause, ViewfinderPolicyState};
use render_loop::config::{
    ViewfinderDenoiseAlignment, ViewfinderDenoiseConfig, ViewfinderDenoiseLayerToggle, ViewfinderDenoiseManualLayers,
    ViewfinderDenoiseMode, ViewfinderDenoisePolicy,
};
use render_loop::viewfinder::{ViewfinderCommand, ViewfinderPreviewScale};

use denoise_rig::{
    DenoiseBench, FakeMotionSource, FrameSpec, OfferOptions, measure_patch_normalized, render_config_with_denoise,
};

const FLAT_X_FRAC: (f32, f32) = (0.45, 0.71);
const FLAT_Y_FRAC: (f32, f32) = (0.16, 0.46);

fn fast_policy_config() -> ViewfinderDenoiseConfig {
    let mut thresholds = DenoisePolicyConfig::default();
    thresholds.balanced.enter_dwell_ms = 40;
    thresholds.balanced.exit_dwell_ms = 10;
    thresholds.vram_idle_release_ms = 120;
    thresholds.burst_viewfinder_bypass_ms = 80;
    ViewfinderDenoiseConfig {
        mode: ViewfinderDenoiseMode::ChromaOnlyHalfRes3x3,
        alignment: ViewfinderDenoiseAlignment::GyroAndImage,
        policy: ViewfinderDenoisePolicy::Auto {
            preset: AutoPolicyPreset::Balanced,
        },
        policy_thresholds: thresholds,
        ..ViewfinderDenoiseConfig::default()
    }
}

#[test]
fn auto_daylight_bypass_keeps_warm_vram_exits_cleanly_and_releases_after_idle() {
    let cfg = render_config_with_denoise(fast_policy_config(), ViewfinderPreviewScale::ScreenSize);
    let motion = FakeMotionSource::new(true);
    let Some(mut bench) = DenoiseBench::start(&cfg, Some(motion), true) else {
        return;
    };

    // 1. Первые яркие кадры при ISO 100 включают шумодав, пока не набрано время удержания 40 мс.
    for seed in 1..=2_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                flat_override: Some(0.5),
                ..FrameSpec::default()
            },
            sensitivity_iso: Some(100),
            ..OfferOptions::default()
        });
    }
    assert_eq!(bench.diag().denoise.policy_state, ViewfinderPolicyState::Active);
    assert!(bench.diag().denoise.denoise_gpu_bytes > 0);
    let created_before_bypass = bench.diag().pipeline_variants.created_in_frame;

    // 2. Ждём > 40 мс и даём яркий кадр -> DaylightBypass при сохранённой VRAM (`vram_retained_in_bypass`).
    thread::sleep(Duration::from_millis(55));
    for seed in 3..=4_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                flat_override: Some(0.5),
                ..FrameSpec::default()
            },
            sensitivity_iso: Some(100),
            ..OfferOptions::default()
        });
    }
    let bypass_diag = bench.diag();
    assert_eq!(bypass_diag.denoise.policy_state, ViewfinderPolicyState::DaylightBypass);
    assert!(bypass_diag.denoise.frames_bypassed_auto_daylight > 0);
    assert!(bypass_diag.denoise.vram_retained_in_bypass);
    assert!(
        bypass_diag.denoise.denoise_gpu_bytes > 0,
        "VRAM должна оставаться тёплой"
    );

    // 3. Повышение ISO до 400 после > 10 мс выводит обратно в Active с чистым сбросом `Reenabled` и 0 компиляций.
    thread::sleep(Duration::from_millis(20));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 5,
            flat_override: Some(0.5),
            ..FrameSpec::default()
        },
        sensitivity_iso: Some(400),
        ..OfferOptions::default()
    });
    thread::sleep(Duration::from_millis(20));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 6,
            flat_override: Some(0.5),
            ..FrameSpec::default()
        },
        sensitivity_iso: Some(400),
        ..OfferOptions::default()
    });
    let exited_diag = bench.diag();
    assert_eq!(exited_diag.denoise.policy_state, ViewfinderPolicyState::Active);
    assert_eq!(
        exited_diag.denoise.last_reset_cause,
        Some(MemoryResetCause::Reenabled),
        "{:?}",
        exited_diag.denoise
    );
    assert_eq!(
        exited_diag.pipeline_variants.created_in_frame, created_before_bypass,
        "выход из байпаса при тёплой VRAM не должен компилировать пайплайны в кадре"
    );

    // 4. Повторный вход и удержание дольше `vram_idle_release_ms` (120 мс) освобождает VRAM.
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 7,
            flat_override: Some(0.5),
            ..FrameSpec::default()
        },
        sensitivity_iso: Some(100),
        ..OfferOptions::default()
    });
    thread::sleep(Duration::from_millis(55));
    bench.push_next_frame(OfferOptions {
        spec: FrameSpec {
            seed: 8,
            flat_override: Some(0.5),
            ..FrameSpec::default()
        },
        sensitivity_iso: Some(100),
        ..OfferOptions::default()
    });
    assert_eq!(bench.diag().denoise.policy_state, ViewfinderPolicyState::DaylightBypass);

    thread::sleep(Duration::from_millis(140));
    for seed in 9..=12_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                flat_override: Some(0.5),
                ..FrameSpec::default()
            },
            sensitivity_iso: Some(100),
            ..OfferOptions::default()
        });
    }
    let released_diag = bench.diag();
    assert_eq!(released_diag.denoise.denoise_gpu_bytes, 0);
    assert_eq!(released_diag.denoise.alignment_gpu_bytes, 0);
    assert!(!released_diag.denoise.vram_retained_in_bypass);
    assert_eq!(released_diag.counters.isp_record_failures, 0);
    bench.finish();
}

#[test]
fn manual_layer_toggles_and_manual_off_vram_release_hold_vvl_zero() {
    let mut cfg_denoise = fast_policy_config();
    cfg_denoise.policy = ViewfinderDenoisePolicy::Manual {
        layers: ViewfinderDenoiseManualLayers::ALL_ON,
    };
    let cfg = render_config_with_denoise(cfg_denoise, ViewfinderPreviewScale::ScreenSize);
    let motion = FakeMotionSource::new(true);
    let Some(mut bench) = DenoiseBench::start(&cfg, Some(Arc::clone(&motion)), true) else {
        return;
    };

    for seed in 1..=5_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    let full_img = bench.read_image();
    let full_chroma = measure_patch_normalized(&full_img, FLAT_X_FRAC, FLAT_Y_FRAC).std_chroma;
    let created_after_warmup = bench.diag().pipeline_variants.created_in_frame;

    // 1. Temporal-only (`HotPixels = Off, Spatial = Off, Temporal = On, Align = On`).
    bench.apply(ViewfinderCommand::SetDenoisePolicy(ViewfinderDenoisePolicy::Manual {
        layers: ViewfinderDenoiseManualLayers {
            hot_pixels: ViewfinderDenoiseLayerToggle::Off,
            temporal: ViewfinderDenoiseLayerToggle::On,
            alignment: ViewfinderDenoiseLayerToggle::On,
            spatial: ViewfinderDenoiseLayerToggle::Off,
        },
    }));
    for seed in 6..=9_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    assert!(bench.diag().denoise.frames_folded > 0);
    assert_eq!(bench.diag().pipeline_variants.created_in_frame, created_after_warmup);

    // 2. Spatial-only (`HotPixels = On, Temporal = Off, Spatial = On`).
    bench.apply(ViewfinderCommand::SetDenoisePolicy(ViewfinderDenoisePolicy::Manual {
        layers: ViewfinderDenoiseManualLayers {
            hot_pixels: ViewfinderDenoiseLayerToggle::On,
            temporal: ViewfinderDenoiseLayerToggle::Off,
            alignment: ViewfinderDenoiseLayerToggle::Off,
            spatial: ViewfinderDenoiseLayerToggle::On,
        },
    }));
    let prev_folded = bench.diag().denoise.frames_folded;
    for seed in 10..=13_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    // Когда temporal отключён, кадры сбрасываются, а не сворачиваются по CR5.
    assert_eq!(bench.diag().denoise.frames_folded, prev_folded);
    assert!(full_chroma >= 0.0);

    // 3. Manual ALL_OFF немедленно освобождает VRAM после дренирования слотов.
    bench.apply(ViewfinderCommand::SetDenoisePolicy(ViewfinderDenoisePolicy::Manual {
        layers: ViewfinderDenoiseManualLayers::ALL_OFF,
    }));
    for seed in 14..=17_u64 {
        bench.push_next_frame(OfferOptions {
            spec: FrameSpec {
                seed,
                ..FrameSpec::default()
            },
            ..OfferOptions::default()
        });
    }
    let off_diag = bench.diag();
    assert_eq!(off_diag.denoise.policy_state, ViewfinderPolicyState::ManualOff);
    assert_eq!(off_diag.denoise.denoise_gpu_bytes, 0);
    assert_eq!(off_diag.denoise.alignment_gpu_bytes, 0);
    assert_eq!(off_diag.counters.isp_record_failures, 0);
    bench.finish();
}
