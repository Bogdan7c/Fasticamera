//! Интеграционные GPU-тесты сетки превью под размер экрана (сессия `08c`, решение `218`):
//! * попиксельный GPU ↔ CPU паритет `AreaBox` (`ViewfinderFrontPass::record_preview_grid` +
//!   `ViewfinderIsp::record_from_cleaned_mosaic`) и `0` NaN;
//! * реальное разрешение `4096×3072 → 1080×1440` и бесшовный переход в `1:1` сенсора при зуме `2.0×`
//!   без реаллокаций GPU-памяти (`retired_planes_count == 0`, неизменная ёмкость `ViewfinderImage`)
//!   с паритетом 1:1 к `Fused`;
//! * инвариантность экспозамера AWB/AE (`< 0.05 EV`) и совпадение нормированных распределений `ColorScopes`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod plane_support;
mod scope_support;
mod viewfinder_support;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::{CropAspect, CropCenter, ViewfinderCrop, ZoomFactor};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use isp_model::cfa::{BayerPattern, CfaCell};
use isp_model::color::stage::{camera_rgb_to_xyz_d50, xyz_d50_to_scene_linear};
use isp_model::demosaic::demosaic;
use isp_model::gamut::compress_to_display_gamut;
use isp_model::image::{CameraMosaic, DisplayEncodedImage, DisplayLinearImage, mosaic_stage};
use isp_model::lens_shading::{CropInValidArea, LensShadingSampling, apply_lens_shading_sampled};
use isp_model::look::stage::apply_look;
use isp_model::params::IspParams;
use isp_model::statistics::{AwbStatistics, AwbStatisticsSettings, TileGrid};
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::apply_tone_curve;
use isp_model::tone::base::{ToneBase, WhitePolicy};
use isp_model::tone::working_stage::{apply_working_base, working_display_to_output, xyz_d50_to_working_scene};
use isp_model::transfer::encode_display;
use isp_model::white_balance::apply_white_balance;
use isp_model::white_level::{WhiteLevelField, WhiteLevelPlane, apply_white_balance_per_point};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::scopes::{ColorScopes, ColorScopesConfig, ScopeFrame, ScopeInput};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, IspStageSet, LargestMosaicConfig, PreviewGridPlan,
    PreviewResolutionPolicy, PreviewSamplingMode, VariantPrewarm, ViewfinderCleanedFrame, ViewfinderFrame,
    ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry, ViewfinderImage,
    ViewfinderIsp, ViewfinderIspConfig, ViewfinderStorageFormat,
};
use lens_shading_support::{asymmetric_map, with_map};
use plane_support::plane_stages;
use scope_contract::{HistogramMode, ScopeImageSize, ScopeKind, ScopeRequest, ScopeScan, VectorscopeAxes};
use scope_model::{ResolvedScope, SampleStride, ScopeModelSettings};
use viewfinder_support::{
    GpuSource, ONE_LSB, ParamsSpec, RawFrame, RunRequest, SourceLayout, UprightPixels, assert_no_validation_errors,
    gpu_context_or_skip, measure_parity_with_pixels, readback, record_and_submit, test_config, upright_pixels,
};

fn cell_front_config(isp: &ViewfinderIspConfig) -> ViewfinderFrontPassConfig {
    ViewfinderFrontPassConfig {
        frame_slots: isp.frame_slots,
        awb_statistics: isp.awb_statistics,
        lens_shading_map: isp.lens_shading_map,
        largest_mosaic: isp.largest_mosaic,
        output_storage: FrontPassOutputStorage::CellImageDn,
        ..ViewfinderFrontPassConfig::default()
    }
}

fn scene_gradient(x: u32, y: u32, width: u32, height: u32, channel: usize) -> f64 {
    let gx = f64::from(x) / f64::from(width.saturating_sub(1).max(1));
    let gy = f64::from(y) / f64::from(height.saturating_sub(1).max(1));
    let wave = 0.06 * ((gx * 3.0 * std::f64::consts::PI).sin() + (gy * 2.0 * std::f64::consts::PI).cos());
    (0.12 + 0.30 * gx + 0.22 * gy + 0.025 * channel as f64 + wave).clamp(0.02, 0.88)
}

/// CPU-эталон `AreaBox` (усреднение нормированных отсчётов по фазам CFA + штатные стадии `isp_model`).
fn cpu_area_box_isp_reference(raw: &RawFrame, params: &IspParams, plan: &PreviewGridPlan) -> UprightPixels {
    let PreviewSamplingMode::AreaBox { .. } = plan.sampling else {
        panic!("ожидался PreviewSamplingMode::AreaBox");
    };
    let out_cw = plan.output_cells.width;
    let out_ch = plan.output_cells.height;
    let src_cw = plan.source_crop.size.width / 2;
    let src_ch = plan.source_crop.size.height / 2;
    let src_off_cx = plan.source_crop.left / 2;
    let src_off_cy = plan.source_crop.top / 2;
    let scale_x = f64::from(src_cw) / f64::from(out_cw);
    let scale_y = f64::from(src_ch) / f64::from(out_ch);

    let out_w = out_cw * 2;
    let out_h = out_ch * 2;
    let mut normalized = vec![0.0_f32; (out_w * out_h) as usize];
    let white = f64::from(params.levels.white());

    for oy in 0..out_ch {
        let y0 = f64::from(oy) * scale_y;
        let y1 = f64::from(oy + 1) * scale_y;
        let iy_start = (y0.floor() as u32).min(src_ch - 1);
        let iy_end = ((y1.ceil() as u32).max(iy_start + 1)).min(src_ch);

        for ox in 0..out_cw {
            let x0 = f64::from(ox) * scale_x;
            let x1 = f64::from(ox + 1) * scale_x;
            let ix_start = (x0.floor() as u32).min(src_cw - 1);
            let ix_end = ((x1.ceil() as u32).max(ix_start + 1)).min(src_cw);

            let mut acc_sl = [0.0_f64; 4];
            let mut sum_w = 0.0_f64;
            for iy in iy_start..iy_end {
                let wy = f64::from(iy + 1).min(y1) - f64::from(iy).max(y0);
                if wy <= 0.0 {
                    continue;
                }
                for ix in ix_start..ix_end {
                    let wx = f64::from(ix + 1).min(x1) - f64::from(ix).max(x0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    sum_w += w;
                    let sx = (src_off_cx + ix) * 2;
                    let sy = (src_off_cy + iy) * 2;
                    for (pos, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
                        let px = sx + dx;
                        let py = sy + dy;
                        let code = f64::from(raw.samples[(py * raw.width + px) as usize]);
                        let black = f64::from(params.levels.black(CfaCell::of_pixel(px, py)));
                        let sl = (code - black) / (white - black);
                        acc_sl[pos] += sl * w;
                    }
                }
            }

            for (pos, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
                let dst_idx = ((oy * 2 + dy) * out_w + (ox * 2 + dx)) as usize;
                normalized[dst_idx] = (acc_sl[pos] / sum_w) as f32;
            }
        }
    }

    let size = PixelSize::new(out_w, out_h);
    let camera_mosaic = CameraMosaic::from_samples(size, params.pattern, normalized, mosaic_stage::Normalized).unwrap();
    let crop_in_valid = CropInValidArea::at(
        plan.cell_image_origin_in_valid.x as u32,
        plan.cell_image_origin_in_valid.y as u32,
        plan.isp_geometry.valid_area.size,
    )
    .unwrap();
    let (shading_corrected, _) = apply_lens_shading_sampled(
        &camera_mosaic,
        &params.lens_shading,
        crop_in_valid,
        LensShadingSampling::PerCellCentre,
    )
    .unwrap();

    let encoded: DisplayEncodedImage = match params.tone_base.working_stage() {
        None => {
            debug_assert!(matches!(params.white_policy, WhitePolicy::SensorLevel));
            let white_balanced = apply_white_balance(&shading_corrected, &params.white_balance);
            let camera_rgb = demosaic(&white_balanced, params.demosaic);
            let xyz = camera_rgb_to_xyz_d50(&camera_rgb, params.color.camera_to_xyz_d50());
            let scene_linear = xyz_d50_to_scene_linear(&xyz, params.color.xyz_d50_to_scene(), params.color.gamut());
            let compressed = compress_to_display_gamut(&scene_linear, &params.gamut_compression);
            let toned = apply_tone_curve(&compressed, &params.tone);
            let looked = apply_look(&toned, &params.look);
            let display_linear = DisplayLinearImage::from_pixels(
                looked.size(),
                looked.pixels().iter().map(|p| p.map(|c| c.clamp(0.0, 1.0))).collect(),
                looked.space(),
            )
            .unwrap();
            encode_display(&display_linear, params.output_profile.transfer())
        }
        Some(base) => {
            let field = WhiteLevelField::new(
                &params.lens_shading,
                &params.white_balance,
                crop_in_valid,
                LensShadingSampling::PerCellCentre,
            );
            let white_balanced = apply_white_balance_per_point(&shading_corrected, &params.white_balance, &field);
            let white_levels = WhiteLevelPlane::for_demosaic(&field, params.demosaic, shading_corrected.size());
            let camera_rgb = demosaic(&white_balanced, params.demosaic);
            let xyz = camera_rgb_to_xyz_d50(&camera_rgb, params.color.camera_to_xyz_d50());
            let working_scene = xyz_d50_to_working_scene(&xyz, base);
            let working_display = apply_working_base(&working_scene, &white_levels, base).unwrap();
            let working_looked = apply_look(&working_display, &params.look);
            let display_linear = working_display_to_output(&working_looked, base);
            encode_display(&display_linear, params.output_profile.transfer())
        }
    };
    upright_pixels(&encoded, plan.isp_geometry.sensor_orientation)
}

#[test]
fn area_box_gpu_matches_cpu_reference_and_has_no_nan() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let isp_config = test_config(ViewfinderStorageFormat::HalfFloatOnly);
    let front_cfg = cell_front_config(&isp_config);
    let mut front = ViewfinderFrontPass::new(&context, &front_cfg).unwrap();
    let mut split_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let shading_map = asymmetric_map(17, 13);

    let valid = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(128, 96),
    };
    let display = vk::Extent2D { width: 45, height: 100 };
    let mut sequence = 1_u64;

    for base in [ToneBase::Legacy, ToneBase::Agx(AgxSettings::default())] {
        for layout in [SourceLayout::Raw16, SourceLayout::Raw10 { padding_bytes: 8 }] {
            let spec = ParamsSpec {
                pattern: BayerPattern::BGGR,
                tone_base: base,
                black: [64.0; 4],
                white: 1023.0,
                ..ParamsSpec::default()
            };
            let raw = RawFrame::from_linear(
                valid.size.width,
                valid.size.height,
                spec.pattern,
                spec.levels(),
                |x, y, ch| scene_gradient(x, y, valid.size.width, valid.size.height, ch),
            );
            let params = with_map(&spec.build(), &shading_map);
            let plan = PreviewGridPlan::resolve(
                valid,
                &ViewfinderCrop::FULL_SENSOR,
                SensorOrientation::Degrees90,
                PreviewResolutionPolicy::ScreenSize {
                    display_logical: display,
                },
            )
            .unwrap();
            assert!(matches!(plan.sampling, PreviewSamplingMode::AreaBox { .. }));
            assert_eq!(
                plan.isp_geometry.output_extent(),
                vk::Extent2D { width: 45, height: 60 }
            );

            let gpu_source = GpuSource::new(&context, &raw, layout);
            run_one_shot_blocking(&context, |cmd| {
                gpu_source
                    .source()
                    .record_acquire_for(&context, cmd, ConsumerStage::Compute);
                let mosaic = front
                    .record_preview_grid(
                        cmd,
                        &ViewfinderFrontFrame {
                            source: &gpu_source.source(),
                            params: &params,
                            geometry: ViewfinderGeometry::from_crop(
                                valid,
                                &ViewfinderCrop::FULL_SENSOR,
                                SensorOrientation::Degrees90,
                            )
                            .unwrap(),
                            awb_mode: FrontPassAwbMode::Compute,
                            frame_slot: 0,
                            stream: StreamGeneration(1),
                            sequence,
                        },
                        &plan,
                    )
                    .unwrap();
                split_isp
                    .record_from_cleaned_mosaic(
                        cmd,
                        &ViewfinderCleanedFrame {
                            mosaic,
                            expected_stream: StreamGeneration(1),
                            params: &params,
                            geometry: plan.isp_geometry,
                            display_color_space: spec.display(),
                            stages: plane_stages(),
                            frame: BackdropFrameNumber(sequence),
                            frame_slot: 0,
                            reader: ConsumerStage::Fragment,
                        },
                    )
                    .unwrap();
                gpu_source
                    .source()
                    .record_release_for(&context, cmd, ConsumerStage::Compute);
                Ok(())
            })
            .unwrap();
            let _front_report = front.collect(0).unwrap();
            let run = readback(&mut split_isp, 0);

            let cpu_ref = cpu_area_box_isp_reference(&raw, &params, &plan);
            let parity = measure_parity_with_pixels(&run, cpu_ref.width, cpu_ref.height, &cpu_ref.pixels);
            assert!(
                parity.nan_pixels.is_none(),
                "обнаружен NaN в AreaBox выходе: {parity:?}"
            );
            assert!(
                parity.max_abs <= 4.0 * ONE_LSB,
                "{base:?} {layout:?}: расхождение AreaBox GPU vs CPU превышает допуск: {parity:?}"
            );
            sequence += 1;
        }
    }

    drop((split_isp, front));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn screen_size_1080x1440_and_zoom_1x1_switch_with_zero_reallocations() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let isp_config = ViewfinderIspConfig {
        largest_mosaic: LargestMosaicConfig {
            width: 4096,
            height: 3072,
        },
        awb_statistics: AwbStatisticsSettings::default(),
        variant_prewarm: VariantPrewarm::OnRenderThread,
        ..test_config(ViewfinderStorageFormat::PreferTenBitUnorm)
    };
    let front_cfg = cell_front_config(&isp_config);
    let mut front = ViewfinderFrontPass::new(&context, &front_cfg).unwrap();
    let mut split_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let mut fused_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();

    let valid = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    };
    let display = vk::Extent2D {
        width: 1080,
        height: 2412,
    };
    let spec = ParamsSpec {
        pattern: BayerPattern::RGGB,
        black: [64.0; 4],
        white: 1023.0,
        ..ParamsSpec::default()
    };
    let params = with_map(&spec.build(), &asymmetric_map(17, 13));
    let raw = RawFrame::from_linear(4096, 3072, spec.pattern, spec.levels(), |x, y, ch| {
        scene_gradient(x, y, 4096, 3072, ch)
    });
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw10 { padding_bytes: 0 });
    let source = gpu_source.source();

    let zooms = [1.0_f32, 1.2, 2.0];
    let mut initial_front_bytes = None;
    let mut initial_image_extent = None;

    for (sequence, zoom) in (1_u64..).zip(zooms) {
        let crop = ViewfinderCrop {
            aspect: CropAspect::SensorNative,
            zoom: ZoomFactor::new(zoom).unwrap(),
            center: CropCenter::ValidAreaCenter,
        };
        let plan = PreviewGridPlan::resolve(
            valid,
            &crop,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::ScreenSize {
                display_logical: display,
            },
        )
        .unwrap();

        let slot = (sequence as usize - 1) % 2;
        run_one_shot_blocking(&context, |cmd| {
            source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
            let mosaic = front
                .record_preview_grid(
                    cmd,
                    &ViewfinderFrontFrame {
                        source: &source,
                        params: &params,
                        geometry: ViewfinderGeometry::from_crop(valid, &crop, SensorOrientation::Degrees90).unwrap(),
                        awb_mode: FrontPassAwbMode::Compute,
                        frame_slot: slot,
                        stream: StreamGeneration(1),
                        sequence,
                    },
                    &plan,
                )
                .unwrap();
            split_isp
                .record_from_cleaned_mosaic(
                    cmd,
                    &ViewfinderCleanedFrame {
                        mosaic,
                        expected_stream: StreamGeneration(1),
                        params: &params,
                        geometry: plan.isp_geometry,
                        display_color_space: spec.display(),
                        stages: plane_stages(),
                        frame: BackdropFrameNumber(sequence),
                        frame_slot: slot,
                        reader: ConsumerStage::Fragment,
                    },
                )
                .unwrap();
            source.record_release_for(&context, cmd, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        let _report = front.collect(slot).unwrap();
        let split_run = readback(&mut split_isp, slot);

        assert_eq!(
            front.retired_planes_count(),
            0,
            "zoom={zoom}: передний проход не должен перевыделять буфер"
        );
        assert_eq!(
            split_isp.retired_objects(),
            0,
            "zoom={zoom}: ISP не должен перевыделять выход/пайплайн"
        );

        let cur_bytes = front.plane_memory_bytes();
        let cur_backing = split_isp.image().unwrap().extent();
        if let Some(prev) = initial_front_bytes {
            assert_eq!(cur_bytes, prev, "объём VRAM front pass не должен меняться при зуме");
            assert_eq!(
                cur_backing,
                initial_image_extent.unwrap(),
                "backing ViewfinderImage должен остаться 1080×1440"
            );
        } else {
            initial_front_bytes = Some(cur_bytes);
            initial_image_extent = Some(cur_backing);
            assert_eq!(
                cur_backing,
                vk::Extent2D {
                    width: 1080,
                    height: 1440
                }
            );
            assert_eq!(split_run.width, 1080);
            assert_eq!(split_run.height, 1440);
        }

        if zoom >= 2.0 {
            assert_eq!(plan.sampling, PreviewSamplingMode::Native1x1);
            assert_eq!(split_run.width, plan.source_crop.size.height / 2);
            assert_eq!(split_run.height, plan.source_crop.size.width / 2);

            let fused_geom = ViewfinderGeometry::from_crop(valid, &crop, SensorOrientation::Degrees90).unwrap();
            let req = RunRequest {
                raw: &raw,
                layout: SourceLayout::Raw10 { padding_bytes: 0 },
                params: &params,
                geometry: fused_geom,
                display: spec.display(),
                stages: IspStageSet::ALL,
            };
            record_and_submit(
                &context,
                &mut fused_isp,
                &req,
                &source,
                0,
                BackdropFrameNumber(sequence),
            );
            let _ = fused_isp.collect(0).unwrap();
            let fused_run = readback(&mut fused_isp, 0);
            let fused_rgb: Vec<[f32; 3]> = fused_run.pixels.iter().map(|p| [p[0], p[1], p[2]]).collect();
            let parity = measure_parity_with_pixels(&split_run, fused_run.width, fused_run.height, &fused_rgb);
            assert!(parity.nan_pixels.is_none());
            assert!(
                parity.max_abs <= 2.0 * ONE_LSB,
                "при 2× зуме Native1x1 должен совпадать с Fused 1:1 crop: {parity:?}"
            );
        }
    }

    drop((gpu_source, fused_isp, split_isp, front));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

fn mean_green_from_awb(stats: &AwbStatistics) -> f64 {
    let mut sum_g = 0_u64;
    let mut used = 0_u64;
    for tile in stats.tiles() {
        sum_g += u64::from(tile.sum_g);
        used += u64::from(tile.used_cells);
    }
    // sum_g суммирует оба зелёных отсчёта в каждой ячейке в шкале quant = 4095.
    (sum_g as f64) / ((used * 2) as f64 * 4095.0)
}

#[test]
fn awb_ae_exposure_and_color_scopes_stay_consistent_between_fused_12mp_scale_and_screen_size() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let isp_config = ViewfinderIspConfig {
        largest_mosaic: LargestMosaicConfig {
            width: 512,
            height: 384,
        },
        awb_statistics: AwbStatisticsSettings {
            grid: TileGrid { columns: 8, rows: 6 },
            ..AwbStatisticsSettings::default()
        },
        ..test_config(ViewfinderStorageFormat::PreferTenBitUnorm)
    };
    let front_cfg = cell_front_config(&isp_config);
    let mut front = ViewfinderFrontPass::new(&context, &front_cfg).unwrap();
    let mut split_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let mut fused_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();

    let scope_settings = ScopeModelSettings::default();
    let mut scopes = ColorScopes::new(
        &context,
        &ColorScopesConfig {
            frame_slots: 2,
            counter_sizing: scope_settings.clone(),
        },
    )
    .unwrap();
    let pic_size = ScopeImageSize::try_new(160, 96).unwrap();
    scopes.prepare_picture(pic_size).unwrap();

    let valid = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(512, 384),
    };
    let display = vk::Extent2D {
        width: 180,
        height: 402,
    };
    let spec = ParamsSpec {
        pattern: BayerPattern::RGGB,
        black: [64.0; 4],
        white: 1023.0,
        ..ParamsSpec::default()
    };
    let params = with_map(&spec.build(), &asymmetric_map(17, 13));
    let raw = RawFrame::from_linear(512, 384, spec.pattern, spec.levels(), |x, y, ch| {
        scene_gradient(x, y, 512, 384, ch)
    });
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw10 { padding_bytes: 0 });
    let source = gpu_source.source();
    let full_geom =
        ViewfinderGeometry::from_crop(valid, &ViewfinderCrop::FULL_SENSOR, SensorOrientation::Degrees90).unwrap();
    let plan = PreviewGridPlan::resolve(
        valid,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: display,
        },
    )
    .unwrap();
    assert!(matches!(plan.sampling, PreviewSamplingMode::AreaBox { .. }));

    // 1. Fused full-sensor + ColorScopes reader
    run_one_shot_blocking(&context, |cmd| {
        source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
        fused_isp
            .record(
                cmd,
                &ViewfinderFrame {
                    source: &source,
                    params: &params,
                    geometry: full_geom,
                    display_color_space: spec.display(),
                    stages: IspStageSet::ALL,
                    frame: BackdropFrameNumber(1),
                    frame_slot: 0,
                    reader: ConsumerStage::Compute,
                },
            )
            .unwrap();
        source.record_release_for(&context, cmd, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let fused_report = fused_isp.collect(0).unwrap();

    // 2. ScreenSize + ColorScopes reader
    run_one_shot_blocking(&context, |cmd| {
        source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
        let mosaic = front
            .record_preview_grid(
                cmd,
                &ViewfinderFrontFrame {
                    source: &source,
                    params: &params,
                    geometry: full_geom,
                    awb_mode: FrontPassAwbMode::Compute,
                    frame_slot: 0,
                    stream: StreamGeneration(1),
                    sequence: 2,
                },
                &plan,
            )
            .unwrap();
        split_isp
            .record_from_cleaned_mosaic(
                cmd,
                &ViewfinderCleanedFrame {
                    mosaic,
                    expected_stream: StreamGeneration(1),
                    params: &params,
                    geometry: plan.isp_geometry,
                    display_color_space: spec.display(),
                    stages: plane_stages(),
                    frame: BackdropFrameNumber(2),
                    frame_slot: 0,
                    reader: ConsumerStage::Compute,
                },
            )
            .unwrap();
        source.record_release_for(&context, cmd, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let screen_front_report = front.collect(0).unwrap();
    let _screen_isp_report = split_isp.collect(0).unwrap();

    // Инвариантность AE по AWB-статистике (< 0.05 EV).
    let g_fused = mean_green_from_awb(&fused_report.awb_statistics.unwrap());
    let g_screen = mean_green_from_awb(&screen_front_report.awb_statistics.unwrap());
    let ev_diff = (g_screen / g_fused).log2().abs();
    assert!(
        ev_diff < 0.05,
        "разница экспозамера EV слишком велика: fused={g_fused:.5}, screen={g_screen:.5}, |ΔEV|={ev_diff:.4}"
    );

    // Сравнение гистограммы Luma на Fused vs ScreenSize через ColorScopes.
    let measure_hist_centroid = |scopes: &mut ColorScopes, image: &ViewfinderImage, slot: usize| {
        let rule = ResolvedScope::resolve(
            &ScopeRequest {
                kind: ScopeKind::Histogram,
                vectorscope_axes: VectorscopeAxes::YCbCrBt709,
                vectorscope_zoom: scope_contract::VectorscopeZoom::Normal,
                cie_diagram: scope_contract::CieDiagram::default(),
                histogram_mode: HistogramMode::Luma,
                scan: ScopeScan::Upright,
                image_size: pic_size,
            },
            &scope_settings,
            isp_model::image::DisplayGamut::DisplayP3,
        )
        .unwrap();
        let every_pixel = ScopeModelSettings {
            histogram_sample_stride: SampleStride::EVERY_PIXEL,
            ..scope_settings.clone()
        };
        run_one_shot_blocking(&context, |cmd| {
            scopes
                .record(
                    cmd,
                    &ScopeFrame {
                        input: ScopeInput {
                            view: image.sampled_view(),
                            window: image.content_window(),
                        },
                        rule: &rule,
                        settings: &every_pixel,
                        picture_size: pic_size,
                        frame_slot: slot,
                    },
                )
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            Ok(())
        })
        .unwrap();
        scopes.release_slot_after_fence(slot).unwrap();
        let counters = scopes.read_back_counters_blocking().unwrap();
        let shape = counters.shape();
        let total = counters.total().max(1) as f64;
        let weighted: f64 = (0..shape.columns())
            .map(|col| f64::from(col) * f64::from(counters.count(0, 0, col).unwrap_or(0)))
            .sum();
        weighted / (total * f64::from(shape.columns().max(1)))
    };

    let fused_centroid = measure_hist_centroid(&mut scopes, fused_isp.image().unwrap(), 0);
    let screen_centroid = measure_hist_centroid(&mut scopes, split_isp.image().unwrap(), 1);
    assert!(
        (fused_centroid - screen_centroid).abs() < 0.02,
        "центроид гистограммы Luma разошёлся: fused={fused_centroid:.4}, screen={screen_centroid:.4}"
    );

    drop((scopes, gpu_source, fused_isp, split_isp, front));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
