//! GPU ↔ CPU паритет [`FusedDenoiser::record_preview_raw`] для экранного превью (сессия `08c`):
//! 1. `AreaBox` (4:3 `128×96 → 45×30` ячеек) по режимам `Off`, `Bilateral5x5`, `ChromaOnlyHalfRes`
//!    при крутой неоднородной карте виньетирования (`steep_map`) против `resample_mosaic_area_box` +
//!    `run_fused_reference_frame` с `noise.scaled_for_averaging(K_eff)`.
//! 2. Бесшовное переключение на том же `FusedDenoiser` с `AreaBox` (`45×30`) на зум `Native1x1` (`32×24`
//!    по центру, `active_cells < capacity_cells`, ненулевой `origin_in_valid_area`) на нескольких кадрах
//!    `Fold`: проверяет `MemoryResetCause::ModeChanged`, сдвиг `mode_flags.zw` и clamp выборок по
//!    `active_cells` (отсутствие протечек из неиспользуемой части текстуры ёмкости).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::{CropAspect, CropCenter, ViewfinderCrop, ZoomFactor};
use denoise_model::anchored::{AlignmentReference, AnchorFrameTracker, AnchoredMemory};
use denoise_model::clip::SaturationLevel;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use denoise_model::preview_resample::resample_mosaic_area_box;
use denoise_model::spatial::SpatialParams;
use denoise_model::{
    BayerLayout, ClipPlane, FrameAlignment, FrameDecision, FrameFacts, FrameInput, FusedReferenceConfig,
    FusedSpatialMode, GainPlane, MemoryLedger, MosaicColour, MosaicPlane, NoiseCheckParams, PlaneGeometry, PlaneOrigin,
    TemporalParams, run_fused_reference_frame,
};
use denoise_vulkan::{FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedRawConfig, FusedRawFrame};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::synthetic::{SyntheticRaw10, SyntheticRaw16};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::cfa::BayerPattern;
use isp_model::image::{CameraMosaic, mosaic_stage};
use isp_model::lens_shading::{CropInValidArea, LensShadingSampling, LensShadingStep, apply_lens_shading_sampled};
use isp_model::params::IspParams;
use isp_model::statistics::{AwbStatisticsSettings, TileGrid};
use isp_model::white_level::WhiteLevelField;
use isp_vulkan::lens_shading_map::LensShadingMapLimits;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, LargestMosaicConfig, PreviewGridPlan, PreviewResolutionPolicy, PreviewSamplingMode,
    ViewfinderGeometry,
};
use noise_model::SampleAveragingFactor;
use support::{exposure, lens_map::steep_map, noise_model, shift, thresholds};

const NORMALIZED_TOLERANCE: f32 = 0.008;

fn make_raw10_padded(
    context: &gpu_vulkan::context::GpuContext,
    width: u32,
    height: u32,
    samples: &[u16],
) -> SyntheticRaw10 {
    let row_bytes = width * 5 / 4 + 8;
    let mut packed = vec![0xA5_u8; (row_bytes * height) as usize];
    for y in 0..height {
        let row = &mut packed[(y * row_bytes) as usize..((y + 1) * row_bytes) as usize];
        for g in 0..(width / 4) {
            let i = (y * width + g * 4) as usize;
            let p = [samples[i], samples[i + 1], samples[i + 2], samples[i + 3]];
            let out = (g * 5) as usize;
            row[out] = (p[0] >> 2) as u8;
            row[out + 1] = (p[1] >> 2) as u8;
            row[out + 2] = (p[2] >> 2) as u8;
            row[out + 3] = (p[3] >> 2) as u8;
            row[out + 4] = ((p[0] & 3) | ((p[1] & 3) << 2) | ((p[2] & 3) << 4) | ((p[3] & 3) << 6)) as u8;
        }
    }
    SyntheticRaw10::new(context, width, height, row_bytes, &packed).unwrap()
}

fn synthetic_raw_frame(width: u32, height: u32, params: &IspParams, seed: u64, dx: f32) -> (Vec<u16>, Vec<f32>) {
    let mut rng = support::Noise::new(seed);
    let black = params.levels.black_pattern();
    let white = params.levels.white();
    let mut raw = vec![0_u16; (width * height) as usize];
    let mut norm = vec![0.0_f32; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let fx = (x as f32 + dx) / width as f32;
            let fy = y as f32 / height as f32;
            let clean = (0.14 + 0.32 * fx + 0.20 * fy + 0.05 * ((fx * 8.0).sin() * (fy * 6.0).cos())).clamp(0.02, 0.85);
            let sigma = (0.0008_f64 * f64::from(clean) + 3.0e-5).sqrt();
            let val = clean + (sigma * rng.gaussian()) as f32;
            let idx = (y * width + x) as usize;
            let b = black[((y % 2) * 2 + (x % 2)) as usize];
            let code = (val * (white - b) + b).round().clamp(0.0, 1023.0) as u16;
            raw[idx] = code;
            norm[idx] = (f32::from(code) - b) / (white - b);
        }
    }
    (raw, norm)
}

#[derive(Clone, Copy)]
struct CropOriginAndSize {
    origin_x: u32,
    origin_y: u32,
    w: u32,
    h: u32,
}

fn build_gains_and_clip_per_cell_centre(
    params: &IspParams,
    valid_size: PixelSize,
    crop: CropOriginAndSize,
    layout: BayerLayout,
) -> (GainPlane, ClipPlane, Vec<f32>, Vec<f32>) {
    let size = PixelSize::new(crop.w, crop.h);
    let geom = PlaneGeometry::new(size, PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
    let wb = params.white_balance.as_array();
    let crop_in_valid = CropInValidArea::at(crop.origin_x, crop.origin_y, valid_size).unwrap();
    let ones = CameraMosaic::from_samples(
        size,
        params.pattern,
        vec![1.0_f32; geom.sample_count()],
        mosaic_stage::Normalized,
    )
    .unwrap();
    let (shading_ones, _) = apply_lens_shading_sampled(
        &ones,
        &params.lens_shading,
        crop_in_valid,
        LensShadingSampling::PerCellCentre,
    )
    .unwrap();
    let white_field = WhiteLevelField::new(
        &params.lens_shading,
        &params.white_balance,
        crop_in_valid,
        LensShadingSampling::PerCellCentre,
    );

    let mut gains = vec![0.0_f32; geom.sample_count()];
    let mut clips = vec![1.0_f32; geom.sample_count()];
    for y in 0..crop.h {
        for x in 0..crop.w {
            let idx = (y * crop.w + x) as usize;
            let wb_c = match geom.colour_at(x, y) {
                MosaicColour::Red => wb[0],
                MosaicColour::GreenOnRedRow | MosaicColour::GreenOnBlueRow => wb[1],
                MosaicColour::Blue => wb[2],
            };
            gains[idx] = shading_ones.sample(x, y) * wb_c;
            clips[idx] = white_field.level_at(x, y);
        }
    }
    (
        GainPlane::new(geom, &gains).unwrap(),
        ClipPlane::new(geom, &clips).unwrap(),
        gains,
        clips,
    )
}

fn read_cell_dn_as_mosaic(
    cleaned: CleanedMosaic<'_>,
    expected_extent: vk::Extent2D,
    expected_origin: vk::Offset2D,
) -> Vec<f32> {
    let CleanedMosaic::Ready(frame) = cleaned else {
        panic!("ожидалась Ready мозаика");
    };
    let CleanedMosaicStorage::CellImageDn(cell_img) = frame.storage else {
        panic!("ожидалось CellImageDn");
    };
    assert_eq!(cell_img.mosaic_extent(), expected_extent);
    assert_eq!(cell_img.origin_in_valid_area(), expected_origin);

    let texels = read_storage_image_rgba(
        cell_img.image(),
        StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
    )
    .unwrap();
    let tex_w = cell_img.image().extent().width;
    let cw = expected_extent.width / 2;
    let ch = expected_extent.height / 2;
    let mut out = vec![0.0_f32; (expected_extent.width * expected_extent.height) as usize];
    for cy in 0..ch {
        for cx in 0..cw {
            let px = texels[(cy * tex_w + cx) as usize];
            let x0 = (cx * 2) as usize;
            let y0 = (cy * 2) as usize;
            let w = expected_extent.width as usize;
            out[y0 * w + x0] = px[0] / 1024.0;
            out[y0 * w + x0 + 1] = px[1] / 1024.0;
            out[(y0 + 1) * w + x0] = px[2] / 1024.0;
            out[(y0 + 1) * w + x0 + 1] = px[3] / 1024.0;
        }
    }
    out
}

#[test]
fn record_preview_raw_area_box_and_zoom_native_match_cpu_reference() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();

    let (src_w, src_h) = (128_u32, 96_u32);
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(src_w, src_h),
    };
    let display = vk::Extent2D { width: 45, height: 100 };
    let pattern = BayerPattern::RGGB;
    let layout = BayerLayout::Rggb;
    let mut params = support::isp_params(pattern);
    params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;
    params.lens_shading = LensShadingStep::Apply(steep_map());

    let plan_1x = PreviewGridPlan::resolve(
        valid_area,
        &ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: display,
        },
    )
    .unwrap();
    assert!(matches!(plan_1x.sampling, PreviewSamplingMode::AreaBox { .. }));
    assert_eq!(plan_1x.output_cells, vk::Extent2D { width: 60, height: 45 });
    assert_eq!(plan_1x.capacity_cells, vk::Extent2D { width: 60, height: 45 });

    let capacity_extent = vk::Extent2D {
        width: plan_1x.capacity_cells.width * 2,
        height: plan_1x.capacity_cells.height * 2,
    };

    let base_noise = noise_model();
    let temporal_params = TemporalParams {
        limit: AccumulationLimit::new(8.0).unwrap(),
        sampler: HistorySampler::CatmullRom,
        saturation: SaturationLevel::DEFAULT,
        alignment_tolerance: AlignmentTolerance::DEFAULT,
    };
    let hot_params = HotPixelParams::default();
    let temporal_knobs = NoiseCheckParams::default();
    let spatial_params = SpatialParams::default();

    let cfg = FusedDenoiserConfig {
        extent: capacity_extent,
        frame_slots: 2,
        hot_enabled: true,
        hot_params,
        static_defect_map: None,
        temporal_knobs,
        temporal_params,
        spatial_mode: FusedSpatialMode::Bilateral5x5,
        spatial_params,
        raw_support: Some(FusedRawConfig {
            awb_statistics: AwbStatisticsSettings {
                grid: TileGrid { columns: 4, rows: 3 },
                ..AwbStatisticsSettings::default()
            },
            lens_shading_map: LensShadingMapLimits::default(),
            largest_mosaic: LargestMosaicConfig {
                width: src_w,
                height: src_h,
            },
        }),
    };
    let mut gpu = FusedDenoiser::new(&context, &cfg).unwrap();

    // Часть 1: AreaBox (45×30 ячеек) для Off, Bilateral5x5, ChromaOnlyHalfRes на кадрах Restart + Fold.
    let area_extent = vk::Extent2D {
        width: plan_1x.output_cells.width * 2,
        height: plan_1x.output_cells.height * 2,
    };
    let area_crop = CropOriginAndSize {
        origin_x: plan_1x.cell_image_origin_in_valid.x as u32,
        origin_y: plan_1x.cell_image_origin_in_valid.y as u32,
        w: area_extent.width,
        h: area_extent.height,
    };
    let (area_gains, area_clips, area_gain_vec, area_clip_vec) =
        build_gains_and_clip_per_cell_centre(&params, plan_1x.isp_geometry.valid_area.size, area_crop, layout);
    let src_geom = PlaneGeometry::new(PixelSize::new(src_w, src_h), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
    let k_eff = SampleAveragingFactor::new(plan_1x.noise_averaging_factor).unwrap();
    let scaled_noise = thresholds(base_noise).scaled_for_averaging(k_eff);

    for (mode_idx, spatial_mode) in [
        FusedSpatialMode::Off,
        FusedSpatialMode::Bilateral5x5,
        FusedSpatialMode::ChromaOnlyHalfRes,
    ]
    .into_iter()
    .enumerate()
    {
        gpu.set_spatial_mode(spatial_mode);
        gpu.reset(denoise_model::MemoryResetCause::ModeChanged);
        let mut ledger = MemoryLedger::new();
        let mut tracker = AnchorFrameTracker::new();
        let mut ref_memory: Option<AnchoredMemory> = None;

        for step in 0_u64..3 {
            let seq = (mode_idx as u64) * 10 + step + 1;
            let dx = if step == 0 { 0.0 } else { 0.5 * step as f32 };
            let delta_dx = if step == 0 { 0.0 } else { 0.5_f64 };
            let (raw_samples, norm_samples) = synthetic_raw_frame(src_w, src_h, &params, seq * 97 + 13, dx);
            let raw10 = make_raw10_padded(&context, src_w, src_h, &raw_samples);
            let source = raw10.source();

            // CPU ресамплинг нормализованной мозаики до виньетирования + Fused CPU reference с K_eff.
            let norm_plane = MosaicPlane::new(src_geom, norm_samples).unwrap();
            let resampled = resample_mosaic_area_box(
                &norm_plane,
                valid_area,
                (plan_1x.output_cells.width, plan_1x.output_cells.height),
                PlaneOrigin { left: 0, top: 0 },
            )
            .unwrap();
            let balanced_samples: Vec<f32> = resampled
                .values()
                .iter()
                .zip(area_gain_vec.iter())
                .zip(area_clip_vec.iter())
                .map(|((&s, &g), &c)| (s * g).min(c))
                .collect();
            let cpu_input_plane = MosaicPlane::new(*resampled.geometry(), balanced_samples).unwrap();

            let alignment = if step == 0 {
                FrameAlignment::AssumedStatic
            } else {
                // `(x + dx)` сдвигает волну влево: отображение «кадр → якорь» переносит +x обратно.
                let scale_x = f64::from(src_w) / f64::from(area_extent.width);
                shift(delta_dx / scale_x, 0.0)
            };
            let facts = denoise_vulkan::TemporalFrameFacts {
                stream: support::stream(),
                sequence: FrameSequence(seq),
                noise: thresholds(base_noise),
                alignment: alignment.clone(),
                alignment_reference: AlignmentReference::PreviousFrame,
                exposure: exposure(100),
            };
            let stream_key = support::stream();
            let cpu_facts = FrameFacts {
                stream: &stream_key,
                sequence: FrameSequence(seq),
                noise: &scaled_noise,
                alignment: &alignment,
                exposure: exposure(100),
            };
            let decision = ledger.decide(&cpu_facts, temporal_params.alignment_tolerance);
            let cpu_res = run_fused_reference_frame(
                &FrameInput {
                    mosaic: &cpu_input_plane,
                    gains: &area_gains,
                    clip: &area_clips,
                },
                &scaled_noise,
                ref_memory.as_ref(),
                &mut tracker,
                &decision,
                AlignmentReference::PreviousFrame,
                &FusedReferenceConfig {
                    hot_enabled: true,
                    hot_params: &hot_params,
                    static_map: None,
                    temporal_knobs: &temporal_knobs,
                    temporal_params: &temporal_params,
                    spatial_mode,
                    spatial_params: &spatial_params,
                    quantize_f16: true,
                },
            )
            .unwrap();

            gpu.prepare_frame(&facts);
            let slot = (seq as usize) % 2;
            run_one_shot_blocking(&context, |cmd| {
                source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
                let _cleaned = gpu
                    .record_preview_raw(
                        cmd,
                        &FusedRawFrame {
                            source: &source,
                            params: &params,
                            geometry: ViewfinderGeometry::from_crop(
                                valid_area,
                                &ViewfinderCrop::FULL_SENSOR,
                                SensorOrientation::Degrees90,
                            )
                            .unwrap(),
                            awb_mode: FrontPassAwbMode::Compute,
                            frame_slot: slot,
                            stream: StreamGeneration(1),
                            sequence: seq,
                        },
                        &plan_1x,
                    )
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
                source.record_release_for(&context, cmd, ConsumerStage::Compute);
                Ok(())
            })
            .unwrap();
            let report = gpu.collect_raw_slot(slot).unwrap();
            assert!(report.awb_statistics.is_some());

            let gpu_mosaic = read_cell_dn_as_mosaic(
                gpu.current_cleaned_mosaic(),
                area_extent,
                plan_1x.cell_image_origin_in_valid,
            );
            let max_abs_norm = gpu_mosaic
                .iter()
                .zip(cpu_res.output.values().iter())
                .zip(area_gain_vec.iter())
                .map(|((a, b), g)| (a - b).abs() / g.max(1.0))
                .fold(0.0_f32, f32::max);
            assert!(
                max_abs_norm <= NORMALIZED_TOLERANCE,
                "AreaBox GPU vs CPU расхождение при mode={spatial_mode:?}, step={step}: max_abs_norm={max_abs_norm}"
            );
            let gpu_cnt_bytes = gpu
                .latest_frame_counts()
                .unwrap()
                .read_bytes_blocking(StorageImagePreviousUse::SampledRead(ConsumerStage::Compute))
                .unwrap();
            let diff_cnts = gpu_cnt_bytes
                .iter()
                .zip(cpu_res.frame_counts.iter())
                .filter(|(g, c)| g != c)
                .count();
            assert!(
                diff_cnts * 20 <= gpu_cnt_bytes.len(),
                "AreaBox слишком много отличий frame_counts при mode={spatial_mode:?}, step={step}: {diff_cnts}/{}",
                gpu_cnt_bytes.len()
            );
            ref_memory = Some(cpu_res.memory);
        }
    }

    // Часть 2: На том же самом FusedDenoiser переходим к зуму 2.0× (Native1x1, 32×24 < capacity 45×30)
    // без сброса руками: проверяем автоматический ModeChanged, offset mode_flags.zw и clamp active_cells.
    let zoom_crop = ViewfinderCrop {
        aspect: CropAspect::SensorNative,
        zoom: ZoomFactor::new(2.0).unwrap(),
        center: CropCenter::ValidAreaCenter,
    };
    let plan_zoom = PreviewGridPlan::resolve(
        valid_area,
        &zoom_crop,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: display,
        },
    )
    .unwrap();
    assert_eq!(plan_zoom.sampling, PreviewSamplingMode::Native1x1);
    assert!(plan_zoom.output_cells.width < plan_1x.capacity_cells.width);
    assert!(plan_zoom.output_cells.height < plan_1x.capacity_cells.height);
    assert_ne!(plan_zoom.cell_image_origin_in_valid, vk::Offset2D { x: 0, y: 0 });

    let zoom_extent = vk::Extent2D {
        width: plan_zoom.output_cells.width * 2,
        height: plan_zoom.output_cells.height * 2,
    };
    let zoom_geom = PlaneGeometry::new(
        PixelSize::new(zoom_extent.width, zoom_extent.height),
        PlaneOrigin { left: 0, top: 0 },
        layout,
    )
    .unwrap();
    let zoom_crop_desc = CropOriginAndSize {
        origin_x: plan_zoom.cell_image_origin_in_valid.x as u32,
        origin_y: plan_zoom.cell_image_origin_in_valid.y as u32,
        w: zoom_extent.width,
        h: zoom_extent.height,
    };
    let (zoom_gains, zoom_clips, zoom_gain_vec, zoom_clip_vec) =
        build_gains_and_clip_per_cell_centre(&params, valid_area.size, zoom_crop_desc, layout);

    gpu.set_spatial_mode(FusedSpatialMode::ChromaOnlyHalfRes);
    let mut zoom_ledger = MemoryLedger::new();
    let mut zoom_tracker = AnchorFrameTracker::new();
    let mut zoom_memory: Option<AnchoredMemory> = None;

    for step in 0_u64..3 {
        let seq = 100 + step;
        let dx = if step == 0 { 0.0 } else { 0.35 * step as f32 };
        let delta_dx = if step == 0 { 0.0 } else { 0.35_f64 };
        let (raw_samples, norm_samples) = synthetic_raw_frame(src_w, src_h, &params, seq * 31 + 7, dx);
        let raw16 = SyntheticRaw16::new(&context, src_w, src_h, &raw_samples).unwrap();
        let source = raw16.source();

        let mut crop_inputs = vec![0.0_f32; (zoom_extent.width * zoom_extent.height) as usize];
        for y in 0..zoom_extent.height {
            for x in 0..zoom_extent.width {
                let sy = zoom_crop_desc.origin_y + y;
                let sx = zoom_crop_desc.origin_x + x;
                let idx = (y * zoom_extent.width + x) as usize;
                let s = norm_samples[(sy * src_w + sx) as usize];
                crop_inputs[idx] = (s * zoom_gain_vec[idx]).min(zoom_clip_vec[idx]);
            }
        }
        let crop_plane = MosaicPlane::new(zoom_geom, crop_inputs).unwrap();

        let alignment = if step == 0 {
            FrameAlignment::AssumedStatic
        } else {
            shift(delta_dx, 0.0)
        };
        let facts = denoise_vulkan::TemporalFrameFacts {
            stream: support::stream(),
            sequence: FrameSequence(seq),
            noise: thresholds(base_noise),
            alignment: alignment.clone(),
            alignment_reference: AlignmentReference::PreviousFrame,
            exposure: exposure(100),
        };
        let zoom_noise = thresholds(base_noise);
        let stream_key = support::stream();
        let cpu_facts = FrameFacts {
            stream: &stream_key,
            sequence: FrameSequence(seq),
            noise: &zoom_noise,
            alignment: &alignment,
            exposure: exposure(100),
        };
        let decision = zoom_ledger.decide(&cpu_facts, temporal_params.alignment_tolerance);
        if step == 0 {
            assert!(matches!(decision, FrameDecision::Restart(_)));
        } else {
            assert!(matches!(decision, FrameDecision::Fold(_)));
        }

        let cpu_res = run_fused_reference_frame(
            &FrameInput {
                mosaic: &crop_plane,
                gains: &zoom_gains,
                clip: &zoom_clips,
            },
            &zoom_noise,
            zoom_memory.as_ref(),
            &mut zoom_tracker,
            &decision,
            AlignmentReference::PreviousFrame,
            &FusedReferenceConfig {
                hot_enabled: true,
                hot_params: &hot_params,
                static_map: None,
                temporal_knobs: &temporal_knobs,
                temporal_params: &temporal_params,
                spatial_mode: FusedSpatialMode::ChromaOnlyHalfRes,
                spatial_params: &spatial_params,
                quantize_f16: true,
            },
        )
        .unwrap();

        gpu.prepare_frame(&facts);
        let slot = (seq as usize) % 2;
        run_one_shot_blocking(&context, |cmd| {
            source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
            gpu.record_preview_raw(
                cmd,
                &FusedRawFrame {
                    source: &source,
                    params: &params,
                    geometry: ViewfinderGeometry::from_crop(valid_area, &zoom_crop, SensorOrientation::Degrees90)
                        .unwrap(),
                    awb_mode: FrontPassAwbMode::Skip,
                    frame_slot: slot,
                    stream: StreamGeneration(1),
                    sequence: seq,
                },
                &plan_zoom,
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            source.record_release_for(&context, cmd, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        let _ = gpu.collect_raw_slot(slot).unwrap();

        if step == 0 {
            assert!(matches!(gpu.last_outcome(), FusedOutcome::Restarted { .. }));
        } else {
            assert!(matches!(gpu.last_outcome(), FusedOutcome::Folded { .. }));
        }

        let gpu_mosaic = read_cell_dn_as_mosaic(
            gpu.current_cleaned_mosaic(),
            zoom_extent,
            plan_zoom.cell_image_origin_in_valid,
        );
        let max_abs_norm = gpu_mosaic
            .iter()
            .zip(cpu_res.output.values().iter())
            .zip(zoom_gain_vec.iter())
            .map(|((a, b), g)| (a - b).abs() / g.max(1.0))
            .fold(0.0_f32, f32::max);
        assert!(
            max_abs_norm <= NORMALIZED_TOLERANCE,
            "Zoom Native1x1 GPU vs CPU расхождение при step={step}: max_abs_norm={max_abs_norm}"
        );
        zoom_memory = Some(cpu_res.memory);
    }

    drop(gpu);
    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
