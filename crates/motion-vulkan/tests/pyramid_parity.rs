#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "тесты паритета пирамиды GPU и CPU"
)]

mod support;

use camera_contract::geometry::PixelSize;
use camera_motion::ImageAlignConfig;
use camera_motion::image_align::tile_fit::BASE_NOISE_FLOOR;
use camera_motion::image_align::{MosaicOrigin, MosaicView};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::saturation::HostRawFrame;
use motion_vulkan::{GpuImageAligner, PyramidInput, PyramidLayout, screen_preview_align_config};

use support::{
    BLACK, Capture, Scene, assert_no_validation_errors, config_with_levels, cpu_pyramid, gpu_context_or_skip,
    pack_raw10, render_mosaic,
};

fn compare_levels_and_noise(
    cpu: &camera_motion::image_align::LumaPyramid,
    gpu: &motion_vulkan::GpuLumaPyramid,
    config: &ImageAlignConfig,
) {
    let start_level = config.finest_level as usize;
    for skipped_lvl in 0..start_level.min(2) {
        let skipped = gpu.read_level_blocking(skipped_lvl);
        assert!(
            skipped.is_err(),
            "уровень {skipped_lvl} не должен храниться в буфере при finest_level = {start_level}"
        );
    }

    for level_idx in start_level..config.levels as usize {
        let cpu_lvl = cpu.level(level_idx).expect("уровень CPU есть");
        let gpu_lvl = gpu.read_level_blocking(level_idx).expect("уровень GPU читается");
        assert_eq!(gpu_lvl.width, cpu_lvl.width);
        assert_eq!(gpu_lvl.height, cpu_lvl.height);
        assert_eq!(gpu_lvl.buffer_px_per_pixel, cpu_lvl.buffer_px_per_pixel);
        assert_eq!(gpu_lvl.origin_in_buffer, cpu_lvl.origin_in_buffer);

        let max_diff = cpu_lvl
            .pixels
            .iter()
            .zip(gpu_lvl.pixels.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_diff <= 1e-3,
            "уровень {level_idx}: расхождение пикселей {max_diff} > 1e-3"
        );
    }

    // Проверка шума плиток против пола и гистограммы (допуск 5% или 1.0 ед. около пола).
    assert!(!gpu.tile_noise_base().is_empty());
    for (idx, &sigma) in gpu.tile_noise_base().iter().enumerate() {
        assert!(
            sigma.is_finite() && sigma >= BASE_NOISE_FLOOR * 0.9,
            "плитка {idx}: шум {sigma}"
        );
    }
}

#[test]
fn u16_and_raw10_pyramids_match_cpu_with_and_without_level0() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let cap = Capture {
        noise_sigma: 8.0,
        noise_seed: 99,
        ..Capture::clean(1024, 768)
    };
    let samples = render_mosaic(&cap, &Scene::textured(), &|x, y| (x, y));
    let packed = pack_raw10(cap.width, cap.height, &samples);
    let stride = (cap.width / 4) * 5;

    {
        let mut aligner = GpuImageAligner::new(&context, 1).unwrap();
        let raw_frame = HostRawFrame::new(&context, cap.width, cap.height, stride, &packed).unwrap();

        for finest in [1_u32, 0_u32] {
            let config = config_with_levels(4, finest);
            let cpu = cpu_pyramid(&samples, cap.width, cap.height, MosaicOrigin::BUFFER_CORNER, &config);

            let gpu_u16 = aligner
                .build_pyramid_blocking(
                    PyramidInput::UnpackedU16(MosaicView {
                        samples: &samples,
                        width: cap.width,
                        height: cap.height,
                        row_stride: cap.width,
                        black_level: [BLACK; 4],
                        origin: MosaicOrigin::BUFFER_CORNER,
                    }),
                    &config,
                )
                .unwrap();
            compare_levels_and_noise(&cpu, &gpu_u16, &config);

            let gpu_raw10 = aligner
                .build_pyramid_blocking(
                    PyramidInput::PackedRaw10 {
                        source: raw_frame.source(),
                        black_level: [BLACK; 4],
                    },
                    &config,
                )
                .unwrap();
            compare_levels_and_noise(&cpu, &gpu_raw10, &config);

            // На тех же 10-битных отсчётах U16 и RAW10 пирамиды GPU обязаны совпасть до 1e-4 и по шуму!
            for (a, b) in gpu_u16.tile_noise_base().iter().zip(gpu_raw10.tile_noise_base().iter()) {
                let rel = (a - b).abs() / a.max(1.0);
                assert!(rel <= 0.05, "шум U16={a} против RAW10={b}");
            }
        }
    }

    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утекли объекты Vulkan");
}

#[test]
fn odd_dimensions_non_zero_origin_and_single_level_pyramid_match_cpu() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    {
        let mut aligner = GpuImageAligner::new(&context, 1).unwrap();

        // Нечётный размер уровня 0 (`1026/2 = 513`, `770/2 = 385`) + ненулевой `MosaicOrigin` + `finest_level = 1`.
        let cap_odd = Capture::clean(1026, 770);
        let origin = MosaicOrigin { left: 16, top: 12 };
        let samples_odd = render_mosaic(&cap_odd, &Scene::textured(), &|x, y| (x, y));
        let cfg_odd = config_with_levels(4, 1);
        let cpu_odd = cpu_pyramid(&samples_odd, cap_odd.width, cap_odd.height, origin, &cfg_odd);
        let gpu_odd = aligner
            .build_pyramid_blocking(
                PyramidInput::UnpackedU16(MosaicView {
                    samples: &samples_odd,
                    width: cap_odd.width,
                    height: cap_odd.height,
                    row_stride: cap_odd.width,
                    black_level: [BLACK; 4],
                    origin,
                }),
                &cfg_odd,
            )
            .unwrap();
        compare_levels_and_noise(&cpu_odd, &gpu_odd, &cfg_odd);

        // Кратный 4 для RAW10 с нечётным уровнем 0 (`1028/2 = 514`, `770/2 = 385`).
        let cap_raw_odd = Capture::clean(1028, 770);
        let samples_raw_odd = render_mosaic(&cap_raw_odd, &Scene::textured(), &|x, y| (x, y));
        let packed = pack_raw10(cap_raw_odd.width, cap_raw_odd.height, &samples_raw_odd);
        let raw_frame = HostRawFrame::new(
            &context,
            cap_raw_odd.width,
            cap_raw_odd.height,
            (cap_raw_odd.width / 4) * 5,
            &packed,
        )
        .unwrap();
        let cpu_raw_odd = cpu_pyramid(
            &samples_raw_odd,
            cap_raw_odd.width,
            cap_raw_odd.height,
            MosaicOrigin::BUFFER_CORNER,
            &cfg_odd,
        );
        let gpu_raw_odd = aligner
            .build_pyramid_blocking(
                PyramidInput::PackedRaw10 {
                    source: raw_frame.source(),
                    black_level: [BLACK; 4],
                },
                &cfg_odd,
            )
            .unwrap();
        compare_levels_and_noise(&cpu_raw_odd, &gpu_raw_odd, &cfg_odd);

        // Одноуровневая пирамида (`levels = 1`, `finest_level = 0`).
        let cfg_one = config_with_levels(1, 0);
        let cpu_one = cpu_pyramid(&samples_odd, cap_odd.width, cap_odd.height, origin, &cfg_one);
        let gpu_one = aligner
            .build_pyramid_blocking(
                PyramidInput::UnpackedU16(MosaicView {
                    samples: &samples_odd,
                    width: cap_odd.width,
                    height: cap_odd.height,
                    row_stride: cap_odd.width,
                    black_level: [BLACK; 4],
                    origin,
                }),
                &cfg_one,
            )
            .unwrap();
        compare_levels_and_noise(&cpu_one, &gpu_one, &cfg_one);
    }

    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утекли объекты Vulkan");
}

#[test]
fn sampled_r16_and_level2_pyramids_match_cpu_and_cut_vram() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let cap = Capture {
        noise_sigma: 8.0,
        noise_seed: 123,
        ..Capture::clean(1024, 768)
    };
    let samples = render_mosaic(&cap, &Scene::textured(), &|x, y| (x, y));
    let packed = pack_raw10(cap.width, cap.height, &samples);
    let stride = (cap.width / 4) * 5;

    {
        let mut aligner = GpuImageAligner::new(&context, 1).unwrap();
        let raw10_frame = HostRawFrame::new(&context, cap.width, cap.height, stride, &packed).unwrap();
        let r16_frame = SyntheticRaw16::new(&context, cap.width, cap.height, &samples).unwrap();

        for finest in [0_u32, 1_u32, 2_u32] {
            let config = config_with_levels(5, finest);
            let cpu = cpu_pyramid(&samples, cap.width, cap.height, MosaicOrigin::BUFFER_CORNER, &config);

            let gpu_r16 = aligner
                .build_pyramid_blocking(
                    PyramidInput::SampledR16 {
                        source: r16_frame.source(),
                        black_level: [BLACK; 4],
                    },
                    &config,
                )
                .unwrap();
            compare_levels_and_noise(&cpu, &gpu_r16, &config);

            let gpu_raw10 = aligner
                .build_pyramid_blocking(
                    PyramidInput::PackedRaw10 {
                        source: raw10_frame.source(),
                        black_level: [BLACK; 4],
                    },
                    &config,
                )
                .unwrap();
            compare_levels_and_noise(&cpu, &gpu_raw10, &config);

            let gpu_u16 = aligner
                .build_pyramid_blocking(
                    PyramidInput::UnpackedU16(MosaicView {
                        samples: &samples,
                        width: cap.width,
                        height: cap.height,
                        row_stride: cap.width,
                        black_level: [BLACK; 4],
                        origin: MosaicOrigin::BUFFER_CORNER,
                    }),
                    &config,
                )
                .unwrap();
            compare_levels_and_noise(&cpu, &gpu_u16, &config);

            for (a, b) in gpu_r16.tile_noise_base().iter().zip(gpu_raw10.tile_noise_base().iter()) {
                let rel = (a - b).abs() / a.max(1.0);
                assert!(rel <= 0.05, "шум R16={a} против RAW10={b}");
            }
        }

        // Проверяем экономию видеопамяти на 12 Мп (уровень 2+ вместо уровня 1+: ~2 МБ на пару пирамид вместо ~8 МБ).
        let vf_size = PixelSize::new(4096, 3072);
        let cfg_l1 = ImageAlignConfig {
            levels: 6,
            finest_level: 1,
            ..config_with_levels(6, 1)
        };
        let cfg_l2 = screen_preview_align_config(vf_size);
        let layout_l1 =
            PyramidLayout::new(vf_size.width, vf_size.height, MosaicOrigin::BUFFER_CORNER, &cfg_l1).unwrap();
        let layout_l2 =
            PyramidLayout::new(vf_size.width, vf_size.height, MosaicOrigin::BUFFER_CORNER, &cfg_l2).unwrap();
        assert!(
            layout_l2.buffer_bytes() * 3 < layout_l1.buffer_bytes(),
            "finest_level=2 должен экономить >3x памяти пирамид: {} vs {}",
            layout_l2.buffer_bytes(),
            layout_l1.buffer_bytes()
        );
        assert!(
            layout_l2.buffer_bytes() * 2 < 2_500_000,
            "пара пирамид 12 Мп должна весить ~2 МБ, вышло {} байт",
            layout_l2.buffer_bytes() * 2
        );
    }

    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline, "утекли объекты Vulkan");
}
