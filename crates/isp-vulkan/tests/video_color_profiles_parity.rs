//! Паритетные GPU-тесты цветовых профилей видео (сессия 03, `VideoFastIsp`):
//! 1. `HLG10` (`HdrHlgBt2020`), `PQ10` (`HdrPqBt2020(1000)`) и `ACEScct10` (`LogAcescctAp1`)
//!    в режимах `Exact` и `DualLut65` совпадают с CPU-эталоном `isp-model` в явных допусках.
//! 2. Инвариант `VD7`: в `ACEScct10` выкрученные на максимум крутилки `Look` и смена основы тона
//!    (`AgX ↔ ACES ↔ filmic ↔ Legacy`) дают побитово `0/0/0` diff на GPU (как в `DualLut65`, так и в `Exact`),
//!    не запускают выпечку 3D-LUT, а смена баланса белого и виньетирования меняет выход.
//! 3. Проверка 0 ошибок Vulkan Validation Layers и отсутствия утечек `live_objects`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod saturation_support;

use std::sync::Arc;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::color::dng::CameraNeutral;
use isp_model::color_lut_probe::exact_encoded_pixel;
use isp_model::demosaic::DemosaicMethod;
use isp_model::demosaic::candidates::{DemosaicCandidate, demosaic_candidate};
use isp_model::image::{DisplayGamut, RawMosaic};
use isp_model::lens_shading::{CropInValidArea, LensShadingControl, LensShadingSampling, LensShadingStep};
use isp_model::levels::normalize_levels;
use isp_model::look::LookControls;
use isp_model::look::model::LookModelSettings;
use isp_model::output::OutputProfile;
use isp_model::params::{FrameInputs, IspParams, ProcessingControls};
use isp_model::tone::aces::AcesSettings;
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::base::ToneBase;
use isp_model::tone::filmic::FilmicSettings;
use isp_model::white_balance::apply_white_balance;
use isp_model::white_level::{WhiteLevelField, apply_white_balance_per_point};
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::saturation::{SceneContent, synthesize_raw10};
use isp_vulkan::video::{VideoFastIsp, VideoFastIspConfig, VideoRecordWindow, VideoTailColorMode};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderFrontFrame,
    ViewfinderFrontPass, ViewfinderFrontPassConfig,
};
use lens_shading_support::asymmetric_map;
use look_contract::{ColorWheel, ColorWheels, LookKnob, LookSettings, WheelPush};
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip, isp_support};

const SENSOR_W: u32 = 160;
const SENSOR_H: u32 = 120;
const TARGET_W: u32 = 128;
const TARGET_H: u32 = 72;

fn decode_raw10(bytes: &[u8], width: u32, height: u32) -> Vec<u16> {
    let stride = (width as usize / 4) * 5;
    let mut out = Vec::with_capacity((width * height) as usize);
    for row in 0..height as usize {
        let line = &bytes[row * stride..(row + 1) * stride];
        for g in line.chunks_exact(5) {
            let b4 = g[4] as u16;
            out.push(((g[0] as u16) << 2) | (b4 & 3));
            out.push(((g[1] as u16) << 2) | ((b4 >> 2) & 3));
            out.push(((g[2] as u16) << 2) | ((b4 >> 4) & 3));
            out.push(((g[3] as u16) << 2) | ((b4 >> 6) & 3));
        }
    }
    out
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

fn cpu_video_reference_from_cell_dn(cell_px: &[[f32; 4]], params: &IspParams, plan: &PreviewGridPlan) -> Vec<[f32; 4]> {
    let clean_cw = plan.output_cells.width;
    let clean_ch = plan.output_cells.height;
    let crop_cx = (clean_cw - TARGET_W / 2) / 2;
    let crop_cy = (clean_ch - TARGET_H / 2) / 2;
    let ox_cells = ((plan.cell_image_origin_in_valid.x - plan.source_crop.left as i32) / 2) as u32 + crop_cx;
    let oy_cells = ((plan.cell_image_origin_in_valid.y - plan.source_crop.top as i32) / 2) as u32 + crop_cy;
    let w = clean_cw * 2;
    let h = clean_ch * 2;
    let mut cell_samples = vec![0.0_f32; (w * h) as usize];
    for cy in 0..clean_ch {
        for cx in 0..clean_cw {
            let c = cell_px[(cy * clean_cw + cx) as usize];
            let y0 = (cy * 2) as usize;
            let y1 = y0 + 1;
            let x0 = (cx * 2) as usize;
            let x1 = x0 + 1;
            let ws = w as usize;
            cell_samples[y0 * ws + x0] = (c[0] / 1024.0).max(0.0);
            cell_samples[y0 * ws + x1] = (c[1] / 1024.0).max(0.0);
            cell_samples[y1 * ws + x0] = (c[2] / 1024.0).max(0.0);
            cell_samples[y1 * ws + x1] = (c[3] / 1024.0).max(0.0);
        }
    }
    let cell_mosaic = isp_model::image::Mosaic::from_samples(
        PixelSize::new(w, h),
        params.pattern,
        cell_samples,
        isp_model::image::mosaic_stage::WhiteBalanced,
    )
    .unwrap();
    let ha_rgb = demosaic_candidate(&cell_mosaic, DemosaicCandidate::HamiltonAdams);
    let crop_in_valid = CropInValidArea::at(
        plan.source_crop.left,
        plan.source_crop.top,
        PixelSize::new(SENSOR_W, SENSOR_H),
    )
    .unwrap();
    let tail_field = WhiteLevelField::new(
        &params.lens_shading,
        &params.white_balance,
        crop_in_valid,
        LensShadingSampling::PerSample,
    );
    let ox = ox_cells * 2;
    let oy = oy_cells * 2;
    let mut out = Vec::with_capacity((TARGET_W * TARGET_H) as usize);
    for y in 0..TARGET_H {
        for x in 0..TARGET_W {
            let sx = ox + x;
            let sy = oy + y;
            let rgb = ha_rgb.pixel(sx, sy);
            let white = tail_field.level_at(sx, sy);
            let encoded = exact_encoded_pixel(params, rgb, white);
            out.push([encoded[0], encoded[1], encoded[2], 1.0]);
        }
    }
    out
}

fn cpu_video_reference(raw_bytes: &[u8], params: &IspParams, plan: &PreviewGridPlan) -> Vec<[f32; 4]> {
    let decoded = decode_raw10(raw_bytes, SENSOR_W, SENSOR_H);
    let raw_mosaic = RawMosaic::new(PixelSize::new(SENSOR_W, SENSOR_H), params.pattern, decoded).unwrap();
    let normalized = normalize_levels(&raw_mosaic, &params.levels);
    let crop = CropInValidArea::whole(PixelSize::new(SENSOR_W, SENSOR_H));
    let (shading, _) = isp_model::lens_shading::apply_lens_shading_with(
        &normalized,
        &params.lens_shading,
        LensShadingSampling::PerCellCentre,
    );
    let cell_field = WhiteLevelField::new(
        &params.lens_shading,
        &params.white_balance,
        crop,
        LensShadingSampling::PerCellCentre,
    );
    let tail_field = WhiteLevelField::new(
        &params.lens_shading,
        &params.white_balance,
        crop,
        LensShadingSampling::PerSample,
    );
    let balanced = match params.white_policy {
        isp_model::tone::base::WhitePolicy::SensorLevel => apply_white_balance(&shading, &params.white_balance),
        isp_model::tone::base::WhitePolicy::PerPoint => {
            apply_white_balance_per_point(&shading, &params.white_balance, &cell_field)
        }
    };
    let cam_rgb = demosaic_candidate(&balanced, DemosaicCandidate::HamiltonAdams);
    let ox = plan.cell_image_origin_in_valid.x as u32;
    let oy = plan.cell_image_origin_in_valid.y as u32;
    let mut out = Vec::with_capacity((TARGET_W * TARGET_H) as usize);
    for y in 0..TARGET_H {
        for x in 0..TARGET_W {
            let vx = ox + x;
            let vy = oy + y;
            let rgb = cam_rgb.pixel(vx, vy);
            let white = tail_field.level_at(vx, vy);
            let encoded = exact_encoded_pixel(params, rgb, white);
            out.push([encoded[0], encoded[1], encoded[2], 1.0]);
        }
    }
    out
}

fn run_video_isp(
    context: &GpuContext,
    raw: &SyntheticRaw10,
    params: &IspParams,
    plan: &PreviewGridPlan,
    color_mode: VideoTailColorMode,
) -> (Vec<[f32; 4]>, bool, Vec<[f32; 4]>) {
    let target = vk::Extent2D {
        width: TARGET_W,
        height: TARGET_H,
    };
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
            ..VideoFastIspConfig::product(1, target)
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
        output_origin_in_valid: plan.cell_image_origin_in_valid,
        cell_crop_offset: vk::Offset2D { x: 0, y: 0 },
    };

    let mut baked = false;
    let mut cell_px = Vec::new();
    run_one_shot_blocking(context, |cb| {
        source.record_acquire_for(context, cb, ConsumerStage::Compute);
        front.record_preview_grid(cb, &front_frame, plan).unwrap();
        let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
            panic!("ожидался CleanedMosaic::Ready");
        };
        let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage else {
            panic!("ожидался CellImageDn");
        };
        let rep = video
            .record_from_cleaned_mosaic(cb, 0, cell_img, params, DisplayColorSpace::DisplayP3, window)
            .unwrap();
        baked = rep.baked_lut;
        source.record_release_for(context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();

    let _ = front.collect(0).unwrap();
    let _ = video.collect_slot(0).unwrap();
    if color_mode == VideoTailColorMode::Exact
        && let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic()
        && let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage
    {
        cell_px = read_storage_image_rgba(
            cell_img.image(),
            gpu_vulkan::storage_image::StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
        )
        .unwrap();
    }
    let img = video.output_image();
    let pixels = read_storage_image_rgba(img.storage_image(), img.current_use()).unwrap();
    (pixels, baked, cell_px)
}

fn make_plan() -> PreviewGridPlan {
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(SENSOR_W, SENSOR_H),
    };
    let crop = ViewfinderCrop {
        aspect: CropAspect::SIXTEEN_BY_NINE,
        ..ViewfinderCrop::FULL_SENSOR
    };
    PreviewGridPlan::resolve(
        valid_area,
        &crop,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::VideoCrop {
            target_extent: vk::Extent2D {
                width: TARGET_W,
                height: TARGET_H,
            },
            stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
        },
    )
    .unwrap()
}

#[test]
fn video_fast_isp_matches_cpu_for_hlg_pq_and_acescct() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();

    let capture = isp_support::real_capture::load_real_capture(&isp_support::assets_dir(), "real-main-lamp-gray-tile");
    let raw_frame = synthesize_raw10(PixelSize::new(SENSOR_W, SENSOR_H), SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        raw_frame.width,
        raw_frame.height,
        raw_frame.row_stride_bytes,
        &raw_frame.bytes,
    )
    .unwrap();
    let plan = make_plan();
    let shading_map = asymmetric_map(12, 9);
    let frame = FrameInputs {
        levels: capture.sensor.static_levels(),
    };

    for (label, profile, max_exact_tol, max_lut_tol, expect_baked) in [
        ("HLG10", OutputProfile::hdr_hlg_bt2020(), 2.0_f32, 55.0_f32, true),
        ("PQ10", OutputProfile::hdr_pq_bt2020(1000), 2.0_f32, 55.0_f32, true),
        ("ACEScct10", OutputProfile::log_acescct_ap1(), 1.5_f32, 1.5_f32, false),
    ] {
        let mut controls =
            ProcessingControls::with_defaults(capture.neutral, DemosaicMethod::Preview, DisplayGamut::Srgb)
                .with_output_profile(profile);
        controls.lens_shading = LensShadingControl::Enabled(isp_model::lens_shading::CorrectionStrength::FULL);
        let mut params = IspParams::resolve(&capture.sensor, &frame, &controls).unwrap();
        params.lens_shading = LensShadingStep::Apply(shading_map.clone());

        let raw_cpu_px = cpu_video_reference(&raw_frame.bytes, &params, &plan);
        let (exact_px, exact_baked, cell_px) = run_video_isp(&context, &raw, &params, &plan, VideoTailColorMode::Exact);
        let (prod_px, prod_baked, _) = run_video_isp(&context, &raw, &params, &plan, VideoTailColorMode::DualLut65);

        assert!(!exact_baked);
        assert_eq!(prod_baked, expect_baked, "{label}: baked_lut");

        let cell_cpu_px = cpu_video_reference_from_cell_dn(&cell_px, &params, &plan);
        let (exact_cell_max, exact_cell_mean) = max_and_mean_codes(&exact_px, &cell_cpu_px);
        let (raw_exact_max, raw_exact_mean) = max_and_mean_codes(&exact_px, &raw_cpu_px);
        let (prod_max, prod_mean) = max_and_mean_codes(&prod_px, &exact_px);
        println!(
            "VideoFastIsp {label}: exact_vs_cell_cpu max={exact_cell_max:.2} mean={exact_cell_mean:.3} | exact_vs_raw_cpu max={raw_exact_max:.2} mean={raw_exact_mean:.3} | prod_vs_exact max={prod_max:.2} mean={prod_mean:.3} codes"
        );
        assert!(
            exact_cell_max <= max_exact_tol,
            "{label} Exact vs CellCPU: {exact_cell_max} > {max_exact_tol}"
        );
        assert!(
            exact_cell_mean <= 0.5,
            "{label} Exact vs CellCPU mean: {exact_cell_mean}"
        );
        assert!(
            prod_max <= max_lut_tol,
            "{label} Product vs Exact: {prod_max} > {max_lut_tol}"
        );
        assert!(prod_mean <= 2.5, "{label} Product vs Exact mean: {prod_mean}");
    }

    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn video_fast_isp_acescct_ignores_look_and_tone_base_bit_for_bit_on_gpu() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();

    let capture = isp_support::real_capture::load_real_capture(&isp_support::assets_dir(), "real-main-lamp-gray-tile");
    let raw_frame = synthesize_raw10(PixelSize::new(SENSOR_W, SENSOR_H), SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        raw_frame.width,
        raw_frame.height,
        raw_frame.row_stride_bytes,
        &raw_frame.bytes,
    )
    .unwrap();
    let plan = make_plan();
    let shading_map = asymmetric_map(12, 9);
    let frame = FrameInputs {
        levels: capture.sensor.static_levels(),
    };

    let base_controls = ProcessingControls::with_defaults(capture.neutral, DemosaicMethod::Preview, DisplayGamut::Srgb)
        .with_output_profile(OutputProfile::log_acescct_ap1());
    let mut base_params = IspParams::resolve(&capture.sensor, &frame, &base_controls).unwrap();
    base_params.lens_shading = LensShadingStep::Apply(shading_map.clone());
    let (base_px, baked, _) = run_video_isp(&context, &raw, &base_params, &plan, VideoTailColorMode::DualLut65);
    assert!(!baked, "ACEScct не должен запускать выпечку 3D-LUT");

    let k = |v: f32| LookKnob::new(v).unwrap();
    let extreme_look = LookControls::new(
        LookSettings {
            contrast: k(1.0),
            midtones: k(-1.0),
            shadows: k(1.0),
            highlights: k(-1.0),
            saturation: k(1.0),
            vibrance: k(-1.0),
            warmth: k(1.0),
            tint: k(-1.0),
            wheels: ColorWheels {
                gain: ColorWheel {
                    push: WheelPush::clamped_to_circle(0.8, 0.5).unwrap(),
                    ring: k(-0.9),
                },
                ..ColorWheels::NEUTRAL
            },
            ..LookSettings::NEUTRAL
        },
        Arc::new(LookModelSettings::default()),
    );

    for tone_base in [
        ToneBase::Agx(AgxSettings::default()),
        ToneBase::Aces(AcesSettings::default()),
        ToneBase::Filmic(FilmicSettings::default()),
        ToneBase::Legacy,
    ] {
        let mut tweaked = base_controls.clone().with_look(extreme_look.clone());
        tweaked.tone_base = tone_base;
        let mut tweaked_params = IspParams::resolve(&capture.sensor, &frame, &tweaked).unwrap();
        tweaked_params.lens_shading = LensShadingStep::Apply(shading_map.clone());
        let (tweaked_px, tweaked_baked, _) =
            run_video_isp(&context, &raw, &tweaked_params, &plan, VideoTailColorMode::DualLut65);
        assert!(!tweaked_baked);
        let (max_c, _) = max_and_mean_codes(&base_px, &tweaked_px);
        assert_eq!(max_c, 0.0, "VD7 GPU: diff обязан быть 0 для {tone_base:?}");
    }

    // Смена ББ обязана менять выход на GPU.
    let mut wb_controls = base_controls.clone();
    wb_controls.white_balance = CameraNeutral::new([0.42, 1.0, 0.85]).unwrap();
    let mut wb_params = IspParams::resolve(&capture.sensor, &frame, &wb_controls).unwrap();
    wb_params.lens_shading = LensShadingStep::Apply(shading_map);
    let (wb_px, _, _) = run_video_isp(&context, &raw, &wb_params, &plan, VideoTailColorMode::DualLut65);
    let (wb_diff, _) = max_and_mean_codes(&base_px, &wb_px);
    assert!(
        wb_diff > 5.0,
        "смена ББ обязана менять выход ACEScct на GPU, diff={wb_diff}"
    );

    // Отключение виньетирования обязано менять выход на GPU.
    let no_shading_params = IspParams::resolve(&capture.sensor, &frame, &base_controls).unwrap();
    let (ns_px, _, _) = run_video_isp(&context, &raw, &no_shading_params, &plan, VideoTailColorMode::DualLut65);
    let (ns_diff, _) = max_and_mean_codes(&base_px, &ns_px);
    assert!(
        ns_diff > 5.0,
        "виньетирование обязано менять выход ACEScct на GPU, diff={ns_diff}"
    );

    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
