//! Пошаговый паритет превью под размер экрана (`denoise_screen`, сессия `08c`) на самом устройстве GPU:
//! * `ds_split_1080` (`ViewfinderFrontPass::record_preview_grid`) vs `resample_mosaic_area_box`;
//! * `ds_fused_*` (`FusedDenoiser::record_preview_raw`) vs `resample_mosaic_area_box` + `run_fused_reference_frame`
//!   с честным пересчётом шума `σ² / K_eff` и пошаговой сверкой опорной памяти.

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::viewfinder_crop::ViewfinderCrop;
use denoise_model::anchored::{
    AnchorFrameTracker, AnchoredMemory, ByteCount, CellGrid, reconstruct_anchored_frame_counts,
    reconstruct_anchored_output,
};
use denoise_model::hot_pixels::{HotPixelParams, run_hot_pixel_correction};
use denoise_model::preview_resample::resample_mosaic_area_box;
use denoise_model::spatial::{SpatialCountInput, SpatialParams};
use denoise_model::{
    BayerLayout, ClipLevel, ClipPlane, FrameDecision, FrameFacts, FrameInput, FusedReferenceConfig, FusedSpatialMode,
    GainPlane, HistorySampler, MemoryLedger, MemoryResetCause, MosaicColour, MosaicPlane, NoiseCheckParams,
    PlaneGeometry, PlaneOrigin, SensorSaturation, run_fused_reference_frame, run_fused_spatial_frame,
};
use denoise_vulkan::{
    FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile, FusedRawConfig, FusedRawFrame,
};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::cfa::BayerPattern;
use isp_model::image::{CameraMosaic, mosaic_stage};
use isp_model::lens_shading::{CropInValidArea, LensShadingSampling, apply_lens_shading_sampled};
use isp_model::params::IspParams;
use isp_model::white_level::WhiteLevelField;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::saturation::{ViewfinderSaturationConfig, synthesize_sequence, synthetic_raw10_holder};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderFrontFrame,
    ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry,
};
use noise_model::SampleAveragingFactor;

use super::{PREVIEW_DISPLAY_LOGICAL, scale_facts_for_preview};
use crate::saturation_bench::catalog::FusedViewfinderBenchMode;
use crate::saturation_bench::fused_stage::adapter::bench_temporal_params;
use crate::saturation_bench::gpu_executor::fused_work::sequence_facts_for;
use crate::saturation_bench::stage_parity::{
    MemoryMismatches, ParityCoverage, StageParityOutcome, StageParityRecord, StageParityRequest,
};
use crate::saturation_bench::temporal_stage::anchored_parity::{ANCHORED_MEM_DN_TOL, within_anchored_output_tolerance};
use crate::saturation_bench::temporal_stage::facts::temporal_facts;

/// Размер кадра паритета (кратен 4 для RAW10); с логическим экраном 135×180 даёт `180×135` ячеек —
/// ровно то же уменьшение `1.422×` (`K_eff ≈ 2.02`), что `4096×3072 → 1440×1080` на OnePlus 11.
pub(super) const PROBE_FRAME_SIZE: PixelSize = PixelSize::new(512, 384);
const PROBE_DISPLAY_LOGICAL: vk::Extent2D = vk::Extent2D {
    width: 135,
    height: 180,
};
const PROBE_STREAM: StreamGeneration = StreamGeneration(7);
const SPLIT_TOLERANCE_TEXT: &str = "area_box f16: out/g ≤ 0.008+5e-3|cpu/g|";
const FUSED_SCREEN_TOLERANCE_TEXT: &str = "area_box+fused TMU: out/g ≤ 0.008+5e-3|cpu/g|; mem ≤ 8 DN";
const F16_MIN_NORMAL: f32 = 6.103_515_6e-5;

/// Формула `new_count = 1 / (1 - w)` резко усиливает малые отклонения веса смешивания (`w = 1 - 1/n`):
/// при `K_eff ≈ 2.02` когерентное округление 8-битного TMU в 3×3 патче `d2_patch` даёт `|Δw| ≤ 0.12`
/// (`< 1 DN` на пикселях), что переходит в `5.0` vs `3.5` по `count`; сломанная формула даёт `|Δw| > 0.12`.
fn within_screen_count_tolerance(gpu_frames: f32, cpu_frames: f32) -> bool {
    if (gpu_frames - cpu_frames).abs() <= 1.0 {
        return true;
    }
    let w_gpu = 1.0 - 1.0 / gpu_frames.max(1.0);
    let w_cpu = 1.0 - 1.0 / cpu_frames.max(1.0);
    (w_gpu - w_cpu).abs() <= 0.12
}

pub(super) fn measure(
    mode: FusedViewfinderBenchMode,
    vf_config: ViewfinderSaturationConfig,
    request: &StageParityRequest<'_>,
) -> StageParityOutcome {
    let result = match mode {
        FusedViewfinderBenchMode::SplitCellOnly => run_split(&vf_config, request),
        FusedViewfinderBenchMode::Fused { sampler, spatial } => {
            run_fused(&vf_config, request, sampler.into_model(), spatial.into_model())
        }
    };
    match result {
        Ok(record) => StageParityOutcome::Measured(record),
        Err(reason) => StageParityOutcome::Unavailable { reason },
    }
}

fn bayer_layout(pattern: BayerPattern) -> Result<BayerLayout, String> {
    if pattern == BayerPattern::BGGR {
        Ok(BayerLayout::Bggr)
    } else if pattern == BayerPattern::GBRG {
        Ok(BayerLayout::Gbrg)
    } else if pattern == BayerPattern::GRBG {
        Ok(BayerLayout::Grbg)
    } else if pattern == BayerPattern::RGGB {
        Ok(BayerLayout::Rggb)
    } else {
        Err(format!("неизвестный CFA-паттерн {pattern:?}"))
    }
}

fn normalize_raw_samples(samples: &[u16], width: u32, height: u32, params: &IspParams) -> Vec<f32> {
    let black = params.levels.black_pattern();
    let white = params.levels.white();
    let mut out = vec![0.0_f32; samples.len()];
    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) as usize;
            let b = black[((y % 2) * 2 + (x % 2)) as usize];
            out[idx] = (f32::from(samples[idx]) - b) / (white - b);
        }
    }
    out
}

fn build_gains_and_clip(
    params: &IspParams,
    plan: &PreviewGridPlan,
    layout: BayerLayout,
) -> Result<(GainPlane, ClipPlane, Vec<f32>, Vec<f32>), String> {
    let w = plan.output_cells.width * 2;
    let h = plan.output_cells.height * 2;
    let size = PixelSize::new(w, h);
    let geom = PlaneGeometry::new(size, PlaneOrigin { left: 0, top: 0 }, layout).map_err(|e| e.to_string())?;
    let wb = params.white_balance.as_array();
    let crop_in_valid = CropInValidArea::at(
        plan.cell_image_origin_in_valid.x as u32,
        plan.cell_image_origin_in_valid.y as u32,
        plan.isp_geometry.valid_area.size,
    )
    .map_err(|e| e.to_string())?;
    let ones = CameraMosaic::from_samples(
        size,
        params.pattern,
        vec![1.0_f32; geom.sample_count()],
        mosaic_stage::Normalized,
    )
    .map_err(|e| e.to_string())?;
    let (shading_ones, _) = apply_lens_shading_sampled(
        &ones,
        &params.lens_shading,
        crop_in_valid,
        LensShadingSampling::PerCellCentre,
    )
    .map_err(|e| e.to_string())?;
    let white_field = WhiteLevelField::new(
        &params.lens_shading,
        &params.white_balance,
        crop_in_valid,
        LensShadingSampling::PerCellCentre,
    );
    let mut gains = vec![0.0_f32; geom.sample_count()];
    let mut clips = vec![1.0_f32; geom.sample_count()];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            let wb_c = match geom.colour_at(x, y) {
                MosaicColour::Red => wb[0],
                MosaicColour::GreenOnRedRow | MosaicColour::GreenOnBlueRow => wb[1],
                MosaicColour::Blue => wb[2],
            };
            gains[idx] = shading_ones.sample(x, y) * wb_c;
            clips[idx] = white_field.level_at(x, y);
        }
    }
    Ok((
        GainPlane::new(geom, &gains).map_err(|e| e.to_string())?,
        ClipPlane::new(geom, &clips).map_err(|e| e.to_string())?,
        gains,
        clips,
    ))
}

fn read_cell_dn_as_mosaic(cleaned: CleanedMosaic<'_>, expected_cells: vk::Extent2D) -> Result<Vec<f32>, String> {
    let CleanedMosaic::Ready(frame) = cleaned else {
        return Err("ожидалась Ready очищенная мозаика".to_owned());
    };
    let CleanedMosaicStorage::CellImageDn(cell_img) = frame.storage else {
        return Err("ожидалось хранилище CellImageDn".to_owned());
    };
    let expected_extent = vk::Extent2D {
        width: expected_cells.width * 2,
        height: expected_cells.height * 2,
    };
    if cell_img.mosaic_extent() != expected_extent {
        return Err(format!(
            "размер CellImageDn GPU {:?} ≠ плану {:?}",
            cell_img.mosaic_extent(),
            expected_extent
        ));
    }
    let texels = read_storage_image_rgba(
        cell_img.image(),
        StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
    )
    .map_err(|e| e.to_string())?;
    let tex_w = cell_img.image().extent().width;
    let cw = expected_cells.width;
    let ch = expected_cells.height;
    let w = expected_extent.width as usize;
    let mut out = vec![0.0_f32; (expected_extent.width * expected_extent.height) as usize];
    for cy in 0..ch {
        for cx in 0..cw {
            let px = texels[(cy * tex_w + cx) as usize];
            let x0 = (cx * 2) as usize;
            let y0 = (cy * 2) as usize;
            out[y0 * w + x0] = px[0] / 1024.0;
            out[y0 * w + x0 + 1] = px[1] / 1024.0;
            out[(y0 + 1) * w + x0] = px[2] / 1024.0;
            out[(y0 + 1) * w + x0 + 1] = px[3] / 1024.0;
        }
    }
    Ok(out)
}

fn resolve_probe_grid(
    frame_size: PixelSize,
    vf_config: &ViewfinderSaturationConfig,
) -> Result<(ViewfinderGeometry, PreviewGridPlan), String> {
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: frame_size,
    };
    let full_geometry =
        ViewfinderGeometry::from_crop(valid_area, &ViewfinderCrop::FULL_SENSOR, vf_config.sensor_orientation)
            .map_err(|e| e.to_string())?;
    let display_logical = if frame_size == PROBE_FRAME_SIZE {
        PROBE_DISPLAY_LOGICAL
    } else {
        PREVIEW_DISPLAY_LOGICAL
    };
    let plan = PreviewGridPlan::resolve(
        valid_area,
        &ViewfinderCrop::FULL_SENSOR,
        vf_config.sensor_orientation,
        PreviewResolutionPolicy::ScreenSize { display_logical },
    )
    .map_err(|e| e.to_string())?;
    Ok((full_geometry, plan))
}

fn run_split(
    vf_config: &ViewfinderSaturationConfig,
    request: &StageParityRequest<'_>,
) -> Result<StageParityRecord, String> {
    let (full_geometry, plan) = resolve_probe_grid(request.frame_size, vf_config)?;
    let layout = bayer_layout(request.params.pattern)?;
    let src_geom =
        PlaneGeometry::new(request.frame_size, PlaneOrigin { left: 0, top: 0 }, layout).map_err(|e| e.to_string())?;
    let (_, _, gains, clips) = build_gains_and_clip(request.params, &plan, layout)?;

    let frames_to_check = request.frames.clamp(1, 4);
    let mut seq_cfg = request.sequence;
    seq_cfg.frames = frames_to_check as usize;
    let raw_frames = synthesize_sequence(&seq_cfg, request.frame_size, 0).map_err(|e| e.to_string())?;
    let holders = raw_frames
        .iter()
        .map(|f| synthetic_raw10_holder(request.context, f))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut front = ViewfinderFrontPass::new(
        request.context,
        &ViewfinderFrontPassConfig {
            frame_slots: 1,
            awb_statistics: vf_config.isp.awb_statistics,
            lens_shading_map: vf_config.isp.lens_shading_map,
            largest_mosaic: vf_config.isp.largest_mosaic,
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        },
    )
    .map_err(|e| e.to_string())?;

    let mut max_abs = 0.0_f32;
    let mut over_tolerance = 0_u64;
    let mut nan_samples = 0_u64;
    let mut first_violation: Option<String> = None;

    for (frame_idx, (raw_frame, holder)) in raw_frames.iter().zip(holders.iter()).enumerate() {
        let source = holder.source();
        let mut inner_err: Option<String> = None;
        run_one_shot_blocking(request.context, |cmd| {
            source.record_acquire_for(request.context, cmd, ConsumerStage::Compute);
            let res = front
                .record_preview_grid(
                    cmd,
                    &ViewfinderFrontFrame {
                        source: &source,
                        params: request.params,
                        geometry: full_geometry,
                        awb_mode: FrontPassAwbMode::Compute,
                        frame_slot: 0,
                        stream: PROBE_STREAM,
                        sequence: frame_idx as u64,
                    },
                    &plan,
                )
                .map_err(|e| e.to_string())
                .map(|_| ());
            source.record_release_for(request.context, cmd, ConsumerStage::Compute);
            if let Err(err) = res {
                inner_err = Some(err.clone());
                return Err(GpuError::InvalidState { what: err });
            }
            Ok(())
        })
        .map_err(|e| inner_err.unwrap_or_else(|| e.to_string()))?;
        front.collect(0).map_err(|e| e.to_string())?;

        let gpu_mosaic = read_cell_dn_as_mosaic(front.current_cleaned_mosaic(), plan.output_cells)?;
        let norm_samples = normalize_raw_samples(
            &raw_frame.samples,
            request.frame_size.width,
            request.frame_size.height,
            request.params,
        );
        let norm_plane = MosaicPlane::new(src_geom, norm_samples).map_err(|e| e.to_string())?;
        let resampled = resample_mosaic_area_box(
            &norm_plane,
            full_geometry.valid_area,
            (plan.output_cells.width, plan.output_cells.height),
            PlaneOrigin { left: 0, top: 0 },
        )
        .map_err(|e| e.to_string())?;

        for (i, ((&gv, &rv), (&g, &c))) in gpu_mosaic
            .iter()
            .zip(resampled.values().iter())
            .zip(gains.iter().zip(clips.iter()))
            .enumerate()
        {
            let cv = (rv * g).min(c);
            if !gv.is_finite() || !cv.is_finite() {
                nan_samples += 1;
                if first_violation.is_none() {
                    first_violation = Some(format!("кадр {frame_idx}, отсчёт {i}: GPU={gv}, CPU={cv}"));
                }
                continue;
            }
            let scale = g.max(1.0);
            let diff = (gv - cv).abs() / scale;
            max_abs = max_abs.max(diff);
            if !within_anchored_output_tolerance(gv / scale, cv / scale, HistorySampler::Bilinear) {
                over_tolerance += 1;
                if first_violation.is_none() {
                    first_violation = Some(format!(
                        "кадр {frame_idx}, отсчёт {i}: GPU={gv:.5}, CPU={cv:.5}, gain={g:.3}, norm_diff={diff:.5}"
                    ));
                }
            }
        }
    }

    Ok(StageParityRecord {
        tolerance: SPLIT_TOLERANCE_TEXT,
        width: plan.output_cells.width * 2,
        height: plan.output_cells.height * 2,
        frames: frames_to_check,
        folded_frames: 0,
        folds_required: 0,
        max_abs,
        over_tolerance,
        nan_samples,
        decision_mismatches: 0,
        memory: MemoryMismatches::default(),
        first_violation,
        coverage: ParityCoverage::default(),
    })
}

fn run_fused(
    vf_config: &ViewfinderSaturationConfig,
    request: &StageParityRequest<'_>,
    sampler: HistorySampler,
    spatial_mode: FusedSpatialMode,
) -> Result<StageParityRecord, String> {
    let (full_geometry, plan) = resolve_probe_grid(request.frame_size, vf_config)?;
    let layout = bayer_layout(request.params.pattern)?;
    let src_geom =
        PlaneGeometry::new(request.frame_size, PlaneOrigin { left: 0, top: 0 }, layout).map_err(|e| e.to_string())?;
    let (gain_plane, clip_plane, gain_vec, clip_vec) = build_gains_and_clip(request.params, &plan, layout)?;
    let k_eff = SampleAveragingFactor::new(plan.noise_averaging_factor).map_err(|e| e.to_string())?;

    let raw_frames = synthesize_sequence(&request.sequence, request.frame_size, 0).map_err(|e| e.to_string())?;
    let holders = raw_frames
        .iter()
        .map(|f| synthetic_raw10_holder(request.context, f))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let temporal_params = bench_temporal_params(sampler)?;
    let temporal_knobs = NoiseCheckParams::default();
    let hot_params = HotPixelParams::default();
    let spatial_params = SpatialParams::default();
    let capacity_extent = vk::Extent2D {
        width: plan.capacity_cells.width * 2,
        height: plan.capacity_cells.height * 2,
    };

    let mut gpu = FusedDenoiser::new(
        request.context,
        &FusedDenoiserConfig {
            extent: capacity_extent,
            frame_slots: 1,
            hot_enabled: true,
            hot_params,
            static_defect_map: None,
            temporal_knobs,
            temporal_params,
            spatial_mode,
            spatial_params,
            raw_support: Some(FusedRawConfig {
                awb_statistics: vf_config.isp.awb_statistics,
                lens_shading_map: vf_config.isp.lens_shading_map,
                largest_mosaic: vf_config.isp.largest_mosaic,
            }),
            pipeline_profile: FusedPipelineProfile::All,
        },
    )
    .map_err(|e| e.to_string())?;
    gpu.reset(MemoryResetCause::Explicit);

    let mut ledger = MemoryLedger::new();
    ledger.request_reset(MemoryResetCause::Explicit);
    let mut tracker = AnchorFrameTracker::new();
    let mut ref_memory: Option<AnchoredMemory> = None;

    let mut max_abs = 0.0_f32;
    let mut over_tolerance = 0_u64;
    let mut nan_samples = 0_u64;
    let mut first_violation: Option<String> = None;
    let mut mem_mismatches = MemoryMismatches::default();
    let mut first_mem_violation: Option<String> = None;
    let (mut folded_frames, mut decision_mismatches) = (0_u32, 0_u32);
    let mut coverage = ParityCoverage::default();
    let (cw, ch) = (plan.output_cells.width, plan.output_cells.height);

    for frame_index in 0..u64::from(request.frames) {
        let seq_idx = (frame_index % raw_frames.len() as u64) as usize;
        let seq_facts =
            scale_facts_for_preview(sequence_facts_for(&request.sequence, frame_index, PROBE_STREAM), &plan);
        let temporal = temporal_facts(&seq_facts).map_err(|e| e.to_string())?;
        let scaled_noise = temporal.noise.scaled_for_averaging(k_eff);

        let decision = ledger.decide(
            &FrameFacts {
                stream: &temporal.stream,
                sequence: temporal.sequence,
                noise: &scaled_noise,
                alignment: &temporal.alignment,
                exposure: temporal.exposure,
            },
            temporal_params.alignment_tolerance,
        );

        gpu.prepare_frame(&temporal);
        let source = holders[seq_idx].source();
        let mut inner_err: Option<String> = None;
        run_one_shot_blocking(request.context, |cmd| {
            source.record_acquire_for(request.context, cmd, ConsumerStage::Compute);
            let res = gpu
                .record_preview_raw(
                    cmd,
                    &FusedRawFrame {
                        source: &source,
                        params: request.params,
                        geometry: full_geometry,
                        awb_mode: FrontPassAwbMode::Compute,
                        frame_slot: 0,
                        stream: PROBE_STREAM,
                        sequence: frame_index,
                    },
                    &plan,
                )
                .map_err(|e| e.to_string())
                .map(|_| ());
            source.record_release_for(request.context, cmd, ConsumerStage::Compute);
            if let Err(err) = res {
                inner_err = Some(err.clone());
                return Err(GpuError::InvalidState { what: err });
            }
            Ok(())
        })
        .map_err(|e| inner_err.unwrap_or_else(|| e.to_string()))?;
        gpu.collect_raw_slot(0).map_err(|e| e.to_string())?;

        let outcome = gpu.last_outcome();
        folded_frames += u32::from(matches!(outcome, FusedOutcome::Folded { .. }));
        let same_kind = matches!(
            (outcome, &decision),
            (FusedOutcome::Restarted { .. }, FrameDecision::Restart(_))
                | (FusedOutcome::Folded { .. }, FrameDecision::Fold(_))
        );
        decision_mismatches += u32::from(!same_kind);

        let norm_samples = normalize_raw_samples(
            &raw_frames[seq_idx].samples,
            request.frame_size.width,
            request.frame_size.height,
            request.params,
        );
        let norm_plane = MosaicPlane::new(src_geom, norm_samples).map_err(|e| e.to_string())?;
        let resampled = resample_mosaic_area_box(
            &norm_plane,
            full_geometry.valid_area,
            (cw, ch),
            PlaneOrigin { left: 0, top: 0 },
        )
        .map_err(|e| e.to_string())?;
        let balanced: Vec<f32> = resampled
            .values()
            .iter()
            .zip(gain_vec.iter())
            .zip(clip_vec.iter())
            .map(|((&s, &g), &c)| {
                let b = (s * g).min(c);
                coverage.input_clipped += u64::from(b >= c);
                coverage.input_zero += u64::from(b <= 0.0);
                b
            })
            .collect();
        let cpu_input_plane = MosaicPlane::new(*resampled.geometry(), balanced).map_err(|e| e.to_string())?;
        let frame_input = FrameInput {
            mosaic: &cpu_input_plane,
            gains: &gain_plane,
            clip: &clip_plane,
        };

        let expected = run_fused_reference_frame(
            &frame_input,
            &scaled_noise,
            ref_memory.as_ref(),
            &mut tracker,
            &decision,
            denoise_model::anchored::AlignmentReference::PreviousFrame,
            &FusedReferenceConfig {
                spatial_mode,
                hot_enabled: true,
                hot_params: &hot_params,
                static_map: None,
                temporal_knobs: &temporal_knobs,
                temporal_params: &temporal_params,
                spatial_params: &spatial_params,
                quantize_f16: true,
            },
        )
        .map_err(|e| e.to_string())?;

        let view = gpu
            .latest_anchored_history()
            .ok_or_else(|| format!("нет опорной памяти после кадра {frame_index}"))?;
        let gpu_mem = read_storage_image_rgba(view.values_dn, view.current_use).map_err(|e| e.to_string())?;
        let gpu_counts = view
            .counts
            .read_bytes_blocking(view.current_use)
            .map_err(|e| e.to_string())?;

        for cell in &gpu_mem {
            for &value in cell {
                coverage.memory_zero += u64::from(value == 0.0);
                coverage.memory_f16_subnormal += u64::from(value != 0.0 && value.abs() < F16_MIN_NORMAL);
            }
        }
        for &byte in &gpu_counts {
            let dec = ByteCount::decode(byte);
            coverage.memory_saturated += u64::from(dec.saturation == SensorSaturation::Saturated);
            coverage.memory_accumulated += u64::from(dec.frames > 1.0);
            coverage.max_count = coverage.max_count.max(dec.frames.round() as u32);
        }

        for (ci, (gc, cc)) in gpu_mem.iter().zip(expected.memory.values_dn().cells()).enumerate() {
            for ch_idx in 0..4 {
                let (gv, cv) = (gc[ch_idx], cc[ch_idx]);
                if !gv.is_finite() || !cv.is_finite() || (gv - cv).abs() > ANCHORED_MEM_DN_TOL {
                    mem_mismatches.values += 1;
                    if first_mem_violation.is_none() {
                        first_mem_violation = Some(format!(
                            "кадр {frame_index}, память яч.{ci}[{ch_idx}]: GPU {gv:.2} DN, CPU {cv:.2} DN"
                        ));
                    }
                }
            }
        }
        for (ci, (&gb, &cb)) in gpu_counts.iter().zip(expected.memory.counts()).enumerate() {
            let g_dec = ByteCount::decode(gb);
            let c_dec = ByteCount::decode(cb);
            if !within_screen_count_tolerance(g_dec.frames, c_dec.frames) {
                mem_mismatches.counts += 1;
                if first_mem_violation.is_none() {
                    first_mem_violation = Some(format!(
                        "кадр {frame_index}, счёт яч.{ci}: GPU {:.1}, CPU {:.1}",
                        g_dec.frames, c_dec.frames
                    ));
                }
            }
            if g_dec.saturation != c_dec.saturation {
                mem_mismatches.marks += 1;
                if first_mem_violation.is_none() {
                    first_mem_violation = Some(format!(
                        "кадр {frame_index}, метка яч.{ci}: GPU {:?}, CPU {:?}",
                        g_dec.saturation, c_dec.saturation
                    ));
                }
            }
        }

        let grid = CellGrid::new(cw, ch, gpu_mem).ok_or_else(|| "размер памяти GPU ≠ сетке".to_owned())?;
        let gpu_memory =
            AnchoredMemory::from_parts(*cpu_input_plane.geometry(), grid, gpu_counts).map_err(|e| e.to_string())?;
        let (expected_output, temporal_out, frame_counts) = match (&decision, expected.anchor_step) {
            (FrameDecision::Fold(plan_fold), Some(step)) => {
                let (after_hot, _) = run_hot_pixel_correction(&frame_input, &scaled_noise, None, &hot_params)
                    .map_err(|e| e.to_string())?;
                let hot_input = FrameInput {
                    mosaic: &after_hot,
                    gains: frame_input.gains,
                    clip: frame_input.clip,
                };
                let t_out = reconstruct_anchored_output(&hot_input, &gpu_memory, &step, plan_fold, &temporal_params)
                    .map_err(|e| e.to_string())?;
                if spatial_mode == FusedSpatialMode::Off {
                    (t_out, None, None)
                } else {
                    let counts = reconstruct_anchored_frame_counts(&hot_input, &gpu_memory, &step, &temporal_params)
                        .map_err(|e| e.to_string())?;
                    let sp_input = FrameInput {
                        mosaic: &t_out,
                        gains: frame_input.gains,
                        clip: frame_input.clip,
                    };
                    let (sp_out, _) = run_fused_spatial_frame(
                        spatial_mode,
                        &sp_input,
                        &scaled_noise,
                        SpatialCountInput::CellByteCounts {
                            counts: &counts,
                            cell_width: cw,
                            cell_height: ch,
                        },
                        &spatial_params,
                    )
                    .map_err(|e| e.to_string())?;
                    (sp_out, Some(t_out), Some(counts))
                }
            }
            _ => (expected.output, None, None),
        };

        let gpu_out = read_cell_dn_as_mosaic(gpu.current_cleaned_mosaic(), plan.output_cells)?;
        let mut spatial_unclipped: Option<MosaicPlane> = None;
        for (i, ((&gv, &cv), (&g, &clip_v))) in gpu_out
            .iter()
            .zip(expected_output.values().iter())
            .zip(gain_vec.iter().zip(clip_vec.iter()))
            .enumerate()
        {
            if !gv.is_finite() || !cv.is_finite() {
                nan_samples += 1;
                if first_violation.is_none() {
                    first_violation = Some(format!("кадр {frame_index}, отсчёт {i}: GPU={gv}, CPU={cv}"));
                }
                continue;
            }
            let scale = g.max(1.0);
            let diff = (gv - cv).abs() / scale;
            max_abs = max_abs.max(diff);
            if within_anchored_output_tolerance(gv / scale, cv / scale, sampler) {
                continue;
            }
            if let (Some(t_out), Some(f_counts)) = (temporal_out.as_ref(), frame_counts.as_ref()) {
                let tv = t_out.values()[i];
                if (tv - clip_v).abs() <= 0.008 * scale + 0.005 * clip_v.abs() {
                    if within_anchored_output_tolerance(gv / scale, tv / scale, sampler) {
                        continue;
                    }
                    if spatial_unclipped.is_none() {
                        let high_clip = ClipLevel::new(1.0e6).map_err(|e| e.to_string())?;
                        let unclipped_plane = ClipPlane::uniform(*cpu_input_plane.geometry(), high_clip);
                        let (out, _) = run_fused_spatial_frame(
                            spatial_mode,
                            &FrameInput {
                                mosaic: t_out,
                                gains: &gain_plane,
                                clip: &unclipped_plane,
                            },
                            &scaled_noise,
                            SpatialCountInput::CellByteCounts {
                                counts: f_counts,
                                cell_width: cw,
                                cell_height: ch,
                            },
                            &spatial_params,
                        )
                        .map_err(|e| e.to_string())?;
                        spatial_unclipped = Some(out);
                    }
                    if spatial_unclipped
                        .as_ref()
                        .is_some_and(|u| within_anchored_output_tolerance(gv / scale, u.values()[i] / scale, sampler))
                    {
                        continue;
                    }
                }
            }
            over_tolerance += 1;
            if first_violation.is_none() {
                first_violation = Some(format!(
                    "кадр {frame_index}, отсчёт {i}: GPU={gv:.5}, CPU={cv:.5}, gain={g:.3}, norm_diff={diff:.5}"
                ));
            }
        }
        ref_memory = Some(gpu_memory);
    }

    Ok(StageParityRecord {
        tolerance: FUSED_SCREEN_TOLERANCE_TEXT,
        width: cw * 2,
        height: ch * 2,
        frames: request.frames,
        folded_frames,
        folds_required: request.frames.saturating_sub(1),
        max_abs,
        over_tolerance,
        nan_samples,
        decision_mismatches,
        memory: mem_mismatches,
        first_violation: first_violation.or(first_mem_violation),
        coverage,
    })
}
