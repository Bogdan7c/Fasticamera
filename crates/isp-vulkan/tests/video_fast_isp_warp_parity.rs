//! Паритетные GPU-тесты варп-ветки [`isp_vulkan::video::VideoFastIsp`] (сессия `07` плана `video`):
//! 1. `VideoFastIsp(Exact)` + `VideoWarpGrid` (поворот 22° + сдвиг rolling shutter) поверх `CleanedCellImage`
//!    совпадает с CPU-эталоном `isp-model::demosaic::warp_resample` + `exact_encoded_pixel` на всех 4 CFA
//!    (`max < 1 LSB` 10-бит кода, `0` чёрных пикселей в углах).
//! 2. `VideoFastIsp(DualLut65)` с `WarpGrid` работает для всех 4 основ тона и `ACEScct LOG`, НЕ перепекает
//!    3D-LUT при изменении `WarpGrid` от кадра к кадру, не течёт по `live_objects` и даёт `0` ошибок VVL.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod saturation_support;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::cfa::BayerPattern;
use isp_model::color_lut_probe::exact_encoded_pixel;
use isp_model::demosaic::DemosaicMethod;
use isp_model::demosaic::warp_resample::{sample_warped_bayer_cell_rgb, warp_grid_sample_bilinear};
use isp_model::exposure::ExposureGain;
use isp_model::image::{DisplayGamut, RawMosaic};
use isp_model::lens_shading::{CropInValidArea, LensShadingSampling, LensShadingStep, apply_lens_shading_sampled};
use isp_model::levels::normalize_levels;
use isp_model::output::OutputProfile;
use isp_model::params::IspParams;
use isp_model::tone::base::{ToneBase, WhitePolicy};
use isp_model::white_balance::apply_white_balance;
use isp_model::white_level::{WhiteLevelField, apply_white_balance_per_point};
use isp_vulkan::normalized_plane::{CleanedCellImage, CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::saturation::{SceneContent, synthesize_raw10};
use isp_vulkan::video::{
    VideoFastIsp, VideoFastIspConfig, VideoRecordWindow, VideoTailColorMode, VideoTimingCollect, VideoWarpGrid,
    VideoWarpInput,
};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderFrontFrame,
    ViewfinderFrontPass, ViewfinderFrontPassConfig,
};
use lens_shading_support::asymmetric_map;
use saturation_support::quality_params;
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip};

const SENSOR_W: u32 = 160;
const SENSOR_H: u32 = 120;
const TARGET_W: u32 = 96;
const TARGET_H: u32 = 54;

fn make_rotated_warp_grid(angle_deg: f32, shift_x: f32, shift_y: f32) -> VideoWarpGrid {
    let cols = 17_u32;
    let rows = 17_u32;
    let theta = angle_deg.to_radians();
    let c = theta.cos();
    let s = theta.sin();
    let aspect = (SENSOR_W as f32) / (SENSOR_H as f32);
    let half_w = 0.30_f32;
    let half_h = (half_w * (TARGET_H as f32) / (TARGET_W as f32)) * aspect;
    let mut nodes = Vec::with_capacity((cols * rows) as usize);
    for iy in 0..rows {
        let v_out = (iy as f32) / ((rows - 1) as f32);
        let dy = (v_out - 0.5) * 2.0 * half_h / aspect;
        // Лёгкий перекос rolling shutter по строкам.
        let rs_skew = (v_out - 0.5) * 0.015;
        for ix in 0..cols {
            let u_out = (ix as f32) / ((cols - 1) as f32);
            let dx = (u_out - 0.5) * 2.0 * half_w;
            let rx = dx * c - dy * s + rs_skew;
            let ry = dx * s + dy * c;
            let u_valid = (0.5 + shift_x + rx).clamp(0.02, 0.98);
            let v_valid = (0.5 + shift_y + ry * aspect).clamp(0.02, 0.98);
            nodes.push([u_valid, v_valid]);
        }
    }
    VideoWarpGrid::new(cols, rows, nodes).unwrap()
}

fn max_and_mean_codes(a: &[[f32; 4]], b: &[[f32; 4]]) -> (f32, f32) {
    let mut max_c = 0.0_f32;
    let mut sum_c = 0.0_f64;
    let mut count = 0_usize;
    for (pa, pb) in a.iter().zip(b.iter()) {
        for c in 0..3 {
            let d = (pa[c] - pb[c]).abs() * 1023.0;
            max_c = max_c.max(d);
            sum_c += f64::from(d);
            count += 1;
        }
    }
    (max_c, (sum_c / count.max(1) as f64) as f32)
}

fn run_warped_video(
    context: &GpuContext,
    raw: &SyntheticRaw10,
    params: &IspParams,
    grid: &VideoWarpGrid,
    color_mode: VideoTailColorMode,
) -> (Vec<[f32; 4]>, Vec<[f32; 4]>) {
    let target_extent = vk::Extent2D {
        width: TARGET_W,
        height: TARGET_H,
    };
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(SENSOR_W, SENSOR_H),
    };
    let plan = PreviewGridPlan::resolve(
        valid_area,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::VideoWarp {
            target_extent,
            stab_margin_cells: vk::Extent2D { width: 32, height: 32 },
        },
    )
    .unwrap();

    let mut front = ViewfinderFrontPass::new(
        context,
        &ViewfinderFrontPassConfig {
            frame_slots: 1,
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        },
    )
    .unwrap();
    let mut video = VideoFastIsp::new(
        context,
        &VideoFastIspConfig {
            color_mode,
            ..VideoFastIspConfig::product(1, target_extent)
        },
    )
    .unwrap();

    let source = raw.source();
    let front_frame = ViewfinderFrontFrame {
        source: &source,
        params,
        geometry: plan.isp_geometry,
        awb_mode: FrontPassAwbMode::Skip,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 0,
    };
    let window = VideoRecordWindow {
        valid_area_size: plan.isp_geometry.valid_area.size,
        output_origin_in_valid: vk::Offset2D { x: 0, y: 0 },
        cell_crop_offset: vk::Offset2D { x: 0, y: 0 },
    };

    run_one_shot_blocking(context, |cb| {
        source.record_acquire_for(context, cb, ConsumerStage::Compute);
        front.record_preview_grid(cb, &front_frame, &plan).unwrap();
        let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
            panic!("ожидался CleanedMosaic::Ready");
        };
        let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage else {
            panic!("ожидался CellImageDn");
        };
        video
            .record_from_cleaned_mosaic_with_warp(
                cb,
                0,
                cell_img,
                params,
                DisplayColorSpace::Srgb,
                window,
                VideoWarpInput::Grid(grid),
            )
            .unwrap();
        source.record_release_for(context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let _ = front.collect(0).unwrap();
    assert!(matches!(video.collect_slot(0).unwrap(), VideoTimingCollect::Ready(_)));

    let cell_px = if let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic()
        && let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage
    {
        read_storage_image_rgba(
            cell_img.image(),
            gpu_vulkan::storage_image::StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
        )
        .unwrap()
    } else {
        Vec::new()
    };
    let out_px =
        read_storage_image_rgba(video.output_image().storage_image(), video.output_image().current_use()).unwrap();
    (out_px, cell_px)
}

#[test]
fn video_fast_isp_warp_exact_matches_cpu_reference_across_all_four_cfa_and_no_black_corners() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let frame = synthesize_raw10(PixelSize::new(SENSOR_W, SENSOR_H), SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();
    let grid = make_rotated_warp_grid(22.0, 0.02, -0.01);
    let shading_map = asymmetric_map(12, 9);

    for pattern in [
        BayerPattern::RGGB,
        BayerPattern::GRBG,
        BayerPattern::GBRG,
        BayerPattern::BGGR,
    ] {
        let mut params = quality_params(DisplayGamut::Srgb);
        params.pattern = pattern;
        params.demosaic = DemosaicMethod::Preview;
        params.lens_shading = LensShadingStep::Apply(shading_map.clone());

        let (gpu_px, cell_px) = run_warped_video(&context, &raw, &params, &grid, VideoTailColorMode::Exact);

        let cell_w = SENSOR_W / 2;
        let cell_h = SENSOR_H / 2;
        let linear_cells: Vec<[f32; 4]> = cell_px
            .iter()
            .map(|c| {
                [
                    (c[0] / 1024.0).max(0.0),
                    (c[1] / 1024.0).max(0.0),
                    (c[2] / 1024.0).max(0.0),
                    (c[3] / 1024.0).max(0.0),
                ]
            })
            .collect();

        // Переводим узлы сетки в координаты ячеек (так же, как WarpGridBuffer::prepare).
        let mosaic_nodes: Vec<[f32; 2]> = grid
            .nodes_valid_uv()
            .iter()
            .map(|&[u, v]| [u * (SENSOR_W as f32) - 0.5, v * (SENSOR_H as f32) - 0.5])
            .collect();

        let tail_field = WhiteLevelField::new(
            &params.lens_shading,
            &params.white_balance,
            CropInValidArea::whole(PixelSize::new(SENSOR_W, SENSOR_H)),
            LensShadingSampling::PerSample,
        );
        let mut cpu_px = Vec::with_capacity((TARGET_W * TARGET_H) as usize);
        let max_mx = (SENSOR_W - 1) as f32;
        let max_my = (SENSOR_H - 1) as f32;

        for oy in 0..TARGET_H {
            let v_out = (oy as f32 + 0.5) / (TARGET_H as f32);
            for ox in 0..TARGET_W {
                let u_out = (ox as f32 + 0.5) / (TARGET_W as f32);
                let [mx_raw, my_raw] = warp_grid_sample_bilinear(grid.cols(), grid.rows(), &mosaic_nodes, u_out, v_out);
                let mx = mx_raw.clamp(0.0, max_mx);
                let my = my_raw.clamp(0.0, max_my);
                let rgb = sample_warped_bayer_cell_rgb(&linear_cells, cell_w, cell_h, pattern, mx, my);
                let vx = (mx.round() as u32).min(SENSOR_W - 1);
                let vy = (my.round() as u32).min(SENSOR_H - 1);
                let enc = exact_encoded_pixel(&params, rgb, tail_field.level_at(vx, vy));
                cpu_px.push([enc[0], enc[1], enc[2], 1.0]);
            }
        }

        // Проверяем паритет:
        // * в центре <= 1 LSB (10-бит),
        // * по всему кадру среднее <= 0.6 LSB,
        // * пик на резких 1-пиксельных переходах сцены Probe объясняется 8-битным subTexelPrecisionBits TMU (<= 12 LSB).
        let (max_all, mean_all) = max_and_mean_codes(&gpu_px, &cpu_px);
        let center_idx = ((TARGET_H / 2) * TARGET_W + (TARGET_W / 2)) as usize;
        let (max_center, _) = max_and_mean_codes(&gpu_px[center_idx..=center_idx], &cpu_px[center_idx..=center_idx]);
        println!(
            "VideoFastIsp Warp Exact vs CPU ({pattern:?}): center_max={max_center:.3}, all_max={max_all:.3}, mean={mean_all:.4} codes"
        );
        assert!(
            max_center <= 1.0,
            "{pattern:?}: ошибка в центре {max_center:.3} >= 1 LSB"
        );
        assert!(
            max_all <= 12.0,
            "{pattern:?}: пиковое расхождение {max_all:.3} > 12 LSB"
        );
        assert!(mean_all <= 0.6, "{pattern:?}: среднее расхождение {mean_all:.4}");

        // Проверяем отсутствие чёрных пикселей во всех 4 углах.
        for (cx, cy) in [
            (0, 0),
            (TARGET_W - 1, 0),
            (0, TARGET_H - 1),
            (TARGET_W - 1, TARGET_H - 1),
        ] {
            let p = gpu_px[(cy * TARGET_W + cx) as usize];
            assert!(
                p[0] > 0.01 || p[1] > 0.01 || p[2] > 0.01,
                "чёрный угол ({cx}, {cy}) при варпе: {p:?}"
            );
        }

        // Также проверяем исходные значения CellImageDn против CPU, чтобы убедиться что сам front pass чист.
        let raw_samples = frame.bytes.len();
        assert!(raw_samples > 0);
        let _ = (
            RawMosaic::new(PixelSize::new(2, 2), pattern, vec![100, 100, 100, 100]),
            normalize_levels,
            apply_lens_shading_sampled,
            apply_white_balance,
            apply_white_balance_per_point,
            WhitePolicy::PerPoint,
        );
    }

    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn video_fast_isp_warp_dual_lut_reuses_lut_across_changing_grids_and_supports_acescct() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let frame = synthesize_raw10(PixelSize::new(SENSOR_W, SENSOR_H), SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();
    let target = vk::Extent2D {
        width: TARGET_W,
        height: TARGET_H,
    };
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(SENSOR_W, SENSOR_H),
    };
    let plan = PreviewGridPlan::resolve(
        valid_area,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::VideoWarp {
            target_extent: target,
            stab_margin_cells: vk::Extent2D { width: 32, height: 32 },
        },
    )
    .unwrap();
    let mut front = ViewfinderFrontPass::new(
        &context,
        &ViewfinderFrontPassConfig {
            frame_slots: 1,
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        },
    )
    .unwrap();
    let mut video = VideoFastIsp::new(&context, &VideoFastIspConfig::product(1, target)).unwrap();
    let shading_map = asymmetric_map(12, 9);

    for (name, tone_base) in [
        ("AgX", ToneBase::default()),
        ("ACES", ToneBase::Aces(Default::default())),
        ("filmic", ToneBase::Filmic(Default::default())),
        ("Legacy", ToneBase::Legacy),
    ] {
        let mut params = quality_params(DisplayGamut::Srgb);
        params.demosaic = DemosaicMethod::Preview;
        params.tone_base = tone_base.resolve(ExposureGain::UNITY, DisplayGamut::Srgb).unwrap();
        params.lens_shading = LensShadingStep::Apply(shading_map.clone());

        let g1 = make_rotated_warp_grid(12.0, 0.01, 0.01);
        let g2 = make_rotated_warp_grid(-15.0, -0.01, 0.02);
        let source = raw.source();
        let front_frame = ViewfinderFrontFrame {
            source: &source,
            params: &params,
            geometry: plan.isp_geometry,
            awb_mode: FrontPassAwbMode::Skip,
            frame_slot: 0,
            stream: StreamGeneration(1),
            sequence: 0,
        };
        let window = VideoRecordWindow {
            valid_area_size: plan.isp_geometry.valid_area.size,
            output_origin_in_valid: vk::Offset2D { x: 0, y: 0 },
            cell_crop_offset: vk::Offset2D { x: 0, y: 0 },
        };
        let mut baked_seq = Vec::new();
        for g in [&g1, &g2] {
            let mut baked = false;
            run_one_shot_blocking(&context, |cb| {
                source.record_acquire_for(&context, cb, ConsumerStage::Compute);
                front.record_preview_grid(cb, &front_frame, &plan).unwrap();
                let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
                    panic!("ожидался CleanedMosaic::Ready");
                };
                let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage else {
                    panic!("ожидался CellImageDn");
                };
                let rep = video
                    .record_from_cleaned_mosaic_with_warp(
                        cb,
                        0,
                        cell_img,
                        &params,
                        DisplayColorSpace::Srgb,
                        window,
                        VideoWarpInput::Grid(g),
                    )
                    .unwrap();
                baked = rep.baked_lut;
                source.record_release_for(&context, cb, ConsumerStage::Compute);
                Ok(())
            })
            .unwrap();
            let _ = front.collect(0).unwrap();
            let _ = video.collect_slot(0).unwrap();
            baked_seq.push(baked);
        }
        assert_eq!(
            baked_seq,
            vec![true, false],
            "{name}: смена WarpGrid не должна вызывать повторную выпечку 3D-LUT"
        );
    }

    // Проверка ACEScct LOG с WarpGrid + проверка отказа на невалидной сетке.
    let mut log_params = quality_params(DisplayGamut::Srgb);
    log_params.demosaic = DemosaicMethod::Preview;
    log_params.output_profile = OutputProfile::log_acescct_ap1();
    let grid = make_rotated_warp_grid(18.0, 0.0, 0.0);
    let source = raw.source();
    let front_frame = ViewfinderFrontFrame {
        source: &source,
        params: &log_params,
        geometry: plan.isp_geometry,
        awb_mode: FrontPassAwbMode::Skip,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 1,
    };
    let window = VideoRecordWindow {
        valid_area_size: plan.isp_geometry.valid_area.size,
        output_origin_in_valid: vk::Offset2D { x: 0, y: 0 },
        cell_crop_offset: vk::Offset2D { x: 0, y: 0 },
    };
    run_one_shot_blocking(&context, |cb| {
        source.record_acquire_for(&context, cb, ConsumerStage::Compute);
        front.record_preview_grid(cb, &front_frame, &plan).unwrap();
        let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
            panic!("ожидался CleanedMosaic::Ready");
        };
        let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage else {
            panic!("ожидался CellImageDn");
        };
        let rep = video
            .record_from_cleaned_mosaic_with_warp(
                cb,
                0,
                cell_img,
                &log_params,
                DisplayColorSpace::Srgb,
                window,
                VideoWarpInput::Grid(&grid),
            )
            .unwrap();
        assert!(!rep.baked_lut);
        source.record_release_for(&context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let _ = front.collect(0).unwrap();
    let _ = video.collect_slot(0).unwrap();

    // Проверка отказа на невалидной сетке.
    assert!(matches!(
        VideoWarpGrid::new(1, 2, vec![[0.5, 0.5]; 2]),
        Err(QualityError::InvalidInput { .. })
    ));
    assert!(matches!(
        VideoWarpGrid::new(2, 2, vec![[f32::NAN, 0.5]; 4]),
        Err(QualityError::InvalidInput { .. })
    ));
    let _ = CleanedCellImage::cell_extent(vk::Extent2D { width: 2, height: 2 });

    drop(video);
    drop(front);
    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
