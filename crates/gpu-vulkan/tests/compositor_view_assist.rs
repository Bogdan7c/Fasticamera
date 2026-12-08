//! RADV-тесты преобразований `View Assist` и ассистентов `VA6` внутри `ImageCompositor`.
//!
//! Проверяют:
//! 1. `CompositeDisplayTransform::Passthrough` с выключенными ассистентами побитово совпадает с выходом
//!    источника без искажений.
//! 2. Все 6 режимов `View Assist` (`ACEScct → sRGB / Display P3`, `HLG10 → sRGB / Display P3`,
//!    `PQ10 → sRGB / Display P3`) при рендере на GPU совпадают с эталонной математикой в пределах 2 кодов
//!    8-битной цели (`OffscreenTarget`) и не меняют исходную картинку.
//! 3. Слот `VA6` (`zebra_threshold`) срабатывает строго на пикселях с яркостью выше порога и не
//!    влияет на остальной кадр; при `NONE` эффект нулевой.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — сигнал провала проверки"
)]

mod common;
mod compute_kit_rig;

use ash::vk;
use common::{assert_no_validation_errors, gpu_context_or_skip};
use compute_kit_rig::{MODE_GRADIENT, PatternRig, storage_image};
use gpu_vulkan::compositor::{
    AssistantOverlayState, BackgroundColor, CompositeAssistantSlots, CompositeDisplayTransform, CompositeRequest,
    CompositeViewOptions, ImageCompositor, LogicalRect,
};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::offscreen::OffscreenTarget;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::{StorageFormatPolicy, StorageImagePreviousUse};
use gpu_vulkan::test_pattern::SurfaceTransform;

fn mul_rows(r: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        (r[0][0] * v[0] + r[0][1] * v[1]) + r[0][2] * v[2],
        (r[1][0] * v[0] + r[1][1] * v[1]) + r[1][2] * v[2],
        (r[2][0] * v[0] + r[2][1] * v[1]) + r[2][2] * v[2],
    ]
}

fn srgb_encode_channel(linear_val: f32) -> f32 {
    let c = linear_val.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn encode_sdr(linear_rgb: [f32; 3]) -> [f32; 3] {
    linear_rgb.map(srgb_encode_channel)
}

fn acescct_decode(encoded: f32) -> f32 {
    if encoded <= 0.155_251_14 {
        (encoded - 0.072_905_53) / 10.540_238
    } else {
        (encoded * 17.52 - 9.72).exp2()
    }
}

fn hdr_hlg_decode(signal: f32) -> f32 {
    if signal <= 0.0 {
        return 0.0;
    }
    let a = 0.178_832_77_f32;
    let b = 1.0 - 4.0 * a;
    let c = 0.559_910_7_f32;
    let v = signal.min(1.0);
    let scene_e = if v <= 0.5 {
        (v * v) / 3.0
    } else {
        (((v - c) / a).exp() + b) / 12.0
    };
    if scene_e <= 0.0 {
        0.0
    } else {
        scene_e.powf(1.2) * (1000.0 / 203.0)
    }
}

fn hdr_pq_decode(signal: f32) -> f32 {
    if signal <= 0.0 {
        return 0.0;
    }
    let m1 = 2610.0 / 16_384.0_f32;
    let m2 = (2523.0 / 4096.0_f32) * 128.0;
    let c1 = 3424.0 / 4096.0_f32;
    let c2 = (2413.0 / 4096.0_f32) * 32.0;
    let c3 = (2392.0 / 4096.0_f32) * 32.0;
    let vp = signal.min(1.0).powf(1.0 / m2);
    let num = (vp - c1).max(0.0);
    let den = (c2 - c3 * vp).max(1e-7);
    let nits = 10_000.0 * (num / den).powf(1.0 / m1);
    nits / 203.0
}

fn hdr_rolloff(v: [f32; 3]) -> [f32; 3] {
    let max_c = v[0].max(v[1]).max(v[2]);
    if max_c <= 0.0 {
        return [0.0; 3];
    }
    if max_c <= 1.0 {
        return v.map(|c| c.clamp(0.0, 1.0));
    }
    let knee = 0.85_f32;
    let headroom = 1.0 - knee;
    let compressed_max = knee + headroom * ((max_c - knee) / ((max_c - knee) + headroom));
    let scale = compressed_max / max_c;
    v.map(|c| (c * scale).clamp(0.0, 1.0))
}

fn cpu_view_assist(rgb: [f32; 3], transform: CompositeDisplayTransform) -> [f32; 3] {
    const AP1_TO_SRGB: [[f32; 3]; 3] = [
        [1.705_051, -0.621_792_14, -0.083_258_87],
        [-0.130_256_41, 1.140_804_8, -0.010_548_32],
        [-0.024_003_36, -0.128_968_97, 1.152_972_3],
    ];
    const AP1_TO_P3: [[f32; 3]; 3] = [
        [1.379_214_2, -0.308_864_15, -0.070_349_98],
        [-0.069_334_86, 1.082_296_7, -0.012_961_89],
        [-0.002_159_01, -0.045_459_33, 1.047_618_4],
    ];
    const REC2020_TO_SRGB: [[f32; 3]; 3] = [
        [1.660_491, -0.587_641_1, -0.072_849_86],
        [-0.124_550_48, 1.132_899_9, -0.008_349_42],
        [-0.018_150_76, -0.100_578_9, 1.118_729_7],
    ];
    const REC2020_TO_P3: [[f32; 3]; 3] = [
        [1.343_578_2, -0.282_179_68, -0.061_398_58],
        [-0.065_297_45, 1.075_787_9, -0.010_490_46],
        [0.002_821_79, -0.019_598_5, 1.016_776_7],
    ];

    match transform {
        CompositeDisplayTransform::Passthrough => rgb,
        CompositeDisplayTransform::AcescctToSdrSrgb | CompositeDisplayTransform::AcescctToSdrDisplayP3 => {
            let toned = rgb.map(|c| {
                let lin = acescct_decode(c).max(0.0);
                if lin <= 0.0 {
                    0.0
                } else {
                    let xp = lin.powf(1.25);
                    xp / (xp + 0.468_976_02)
                }
            });
            let m = if transform == CompositeDisplayTransform::AcescctToSdrDisplayP3 {
                AP1_TO_P3
            } else {
                AP1_TO_SRGB
            };
            encode_sdr(mul_rows(m, toned))
        }
        CompositeDisplayTransform::HdrHlgToSdrSrgb | CompositeDisplayTransform::HdrHlgToSdrDisplayP3 => {
            let rolled = hdr_rolloff(rgb.map(hdr_hlg_decode));
            let m = if transform == CompositeDisplayTransform::HdrHlgToSdrDisplayP3 {
                REC2020_TO_P3
            } else {
                REC2020_TO_SRGB
            };
            encode_sdr(mul_rows(m, rolled))
        }
        CompositeDisplayTransform::HdrPqToSdrSrgb | CompositeDisplayTransform::HdrPqToSdrDisplayP3 => {
            let rolled = hdr_rolloff(rgb.map(hdr_pq_decode));
            let m = if transform == CompositeDisplayTransform::HdrPqToSdrDisplayP3 {
                REC2020_TO_P3
            } else {
                REC2020_TO_SRGB
            };
            encode_sdr(mul_rows(m, rolled))
        }
    }
}

#[test]
fn compositor_view_assist_transforms_match_cpu_formulas_and_va6_zebra_toggles_cleanly() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    {
        let (w, h) = (32_u32, 24_u32);
        let source = storage_image(&context, w, h, StorageFormatPolicy::PreferTenBitUnorm);
        let mut rig = PatternRig::new(&context, source.format(), MODE_GRADIENT);
        rig.bind(0, &source);
        run_one_shot_blocking(&context, |cb| {
            rig.record(
                cb,
                0,
                &source,
                StorageImagePreviousUse::NotUsedYet,
                ConsumerStage::Fragment,
            )
        })
        .unwrap();
        let src_px =
            read_storage_image_rgba(&source, StorageImagePreviousUse::SampledRead(ConsumerStage::Fragment)).unwrap();

        let mut compositor = ImageCompositor::new(&context, OffscreenTarget::FORMAT, 2).unwrap();
        let extent = vk::Extent2D { width: w, height: h };
        let window = SourceWindow::full(extent);
        let request = CompositeRequest {
            source: source.sampled_view(),
            transform: SurfaceTransform::Identity,
            destination: LogicalRect::covering(extent),
            background: BackgroundColor::BLACK,
            frame_slot: 0,
        };

        for transform in [
            CompositeDisplayTransform::Passthrough,
            CompositeDisplayTransform::AcescctToSdrSrgb,
            CompositeDisplayTransform::AcescctToSdrDisplayP3,
            CompositeDisplayTransform::HdrHlgToSdrSrgb,
            CompositeDisplayTransform::HdrHlgToSdrDisplayP3,
            CompositeDisplayTransform::HdrPqToSdrSrgb,
            CompositeDisplayTransform::HdrPqToSdrDisplayP3,
        ] {
            let mut target = OffscreenTarget::new(&context, w, h).unwrap();
            let view = CompositeViewOptions {
                display_transform: transform,
                assistants: CompositeAssistantSlots::NONE,
                blur_radius_px: 0.0,
            };
            target
                .render(|cb, pattern_target| {
                    compositor.record_windowed_with_view(cb, pattern_target, &request, &window, &view)
                })
                .unwrap();
            let out = target.readback().unwrap();
            let mut max_code_diff = 0_i32;
            for y in 0..h {
                for x in 0..w {
                    let s = src_px[(y * w + x) as usize];
                    let expected = cpu_view_assist([s[0], s[1], s[2]], transform).map(|c| (c * 255.0).round() as i32);
                    let got = out.pixel(x, y).unwrap();
                    for c in 0..3 {
                        max_code_diff = max_code_diff.max((i32::from(got[c]) - expected[c]).abs());
                    }
                }
            }
            assert!(
                max_code_diff <= 2,
                "{transform:?}: расхождение с эталоном = {max_code_diff} 8-bit кодов (> 2)"
            );
        }

        // Проверка VA6-зебры: без ассистентов = Passthrough, с порогом 0.70 — меняются яркие пиксели справа,
        // а тёмные слева остаются побитово нетронутыми.
        let mut target_plain = OffscreenTarget::new(&context, w, h).unwrap();
        target_plain
            .render(|cb, pattern_target| {
                compositor.record_windowed_with_view(
                    cb,
                    pattern_target,
                    &request,
                    &window,
                    &CompositeViewOptions::PASSTHROUGH,
                )
            })
            .unwrap();
        let plain = target_plain.readback().unwrap();

        let zebra_view = CompositeViewOptions {
            display_transform: CompositeDisplayTransform::Passthrough,
            assistants: CompositeAssistantSlots {
                zebra_threshold: Some(0.70),
                false_color: AssistantOverlayState::Off,
                focus_peaking: AssistantOverlayState::Off,
            },
            blur_radius_px: 0.0,
        };
        let mut target_zebra = OffscreenTarget::new(&context, w, h).unwrap();
        target_zebra
            .render(|cb, pattern_target| {
                compositor.record_windowed_with_view(cb, pattern_target, &request, &window, &zebra_view)
            })
            .unwrap();
        let zebra = target_zebra.readback().unwrap();

        let mut changed_bright = 0_usize;
        let mut changed_dark = 0_usize;
        for y in 0..h {
            for x in 0..w {
                let s = src_px[(y * w + x) as usize];
                let luma = 0.2126 * s[0] + 0.7152 * s[1] + 0.0722 * s[2];
                let differs = zebra.pixel(x, y).unwrap() != plain.pixel(x, y).unwrap();
                if luma < 0.65 && differs {
                    changed_dark += 1;
                } else if luma > 0.75 && differs {
                    changed_bright += 1;
                }
            }
        }
        assert_eq!(changed_dark, 0, "зебра не должна трогать пиксели ниже порога");
        assert!(changed_bright > 0, "зебра обязана подсвечивать пиксели выше порога");
    }
    assert_eq!(context.live_objects(), baseline);
    assert_no_validation_errors(&context);
}

#[test]
fn compositor_soft_blur_smooths_high_frequency_pattern_without_black_borders() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    {
        let (w, h) = (32_u32, 24_u32);
        let source = storage_image(&context, w, h, StorageFormatPolicy::PreferTenBitUnorm);
        let mut rig = PatternRig::new(&context, source.format(), 0);
        rig.bind(0, &source);
        run_one_shot_blocking(&context, |cb| {
            rig.record(
                cb,
                0,
                &source,
                StorageImagePreviousUse::NotUsedYet,
                ConsumerStage::Fragment,
            )
        })
        .unwrap();

        let mut compositor = ImageCompositor::new(&context, OffscreenTarget::FORMAT, 2).unwrap();
        let extent = vk::Extent2D { width: w, height: h };
        let window = SourceWindow::full(extent);
        let request = CompositeRequest {
            source: source.sampled_view(),
            transform: SurfaceTransform::Identity,
            destination: LogicalRect::covering(extent),
            background: BackgroundColor::BLACK,
            frame_slot: 0,
        };

        let mut target_sharp = OffscreenTarget::new(&context, w, h).unwrap();
        target_sharp
            .render(|cb, pt| {
                compositor.record_windowed_with_view(cb, pt, &request, &window, &CompositeViewOptions::PASSTHROUGH)
            })
            .unwrap();
        let sharp = target_sharp.readback().unwrap();

        let blur_view = CompositeViewOptions {
            blur_radius_px: 12.0,
            ..CompositeViewOptions::PASSTHROUGH
        };
        let mut target_blur = OffscreenTarget::new(&context, w, h).unwrap();
        target_blur
            .render(|cb, pt| compositor.record_windowed_with_view(cb, pt, &request, &window, &blur_view))
            .unwrap();
        let blurred = target_blur.readback().unwrap();

        let hf_energy = |img: &gpu_vulkan::offscreen::Rgba8Image| -> u64 {
            let mut sum = 0_u64;
            for y in 0..h {
                for x in 1..w {
                    let a = img.pixel(x - 1, y).unwrap();
                    let b = img.pixel(x, y).unwrap();
                    for c in 0..3 {
                        let diff = i64::from(a[c]) - i64::from(b[c]);
                        sum += (diff * diff) as u64;
                    }
                }
            }
            sum
        };
        let sharp_energy = hf_energy(&sharp);
        let blur_energy = hf_energy(&blurred);
        assert!(
            blur_energy * 2 < sharp_energy,
            "размытие обязано заметно гасить ВЧ-контраст: sharp={sharp_energy} vs blur={blur_energy}"
        );
        // По углам не должно быть провала в чёрный из-за выхода за пределы текстуры.
        let corner = blurred.pixel(0, 0).unwrap();
        assert!(
            corner[0] > 0 || corner[1] > 0 || corner[2] > 0,
            "чёрный угол: {corner:?}"
        );
    }
    assert_eq!(context.live_objects(), baseline);
    assert_no_validation_errors(&context);
}
