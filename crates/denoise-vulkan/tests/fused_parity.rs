//! GPU-паритет `FusedDenoiser`:
//! 1. Сравнение `MosaicStage::InPlace` против CPU-эталона `denoise_model::run_fused_reference_frame`
//!    по всем режимам (`Off`, `Bilateral5x5`, `ChromaOnlyHalfRes`), включая Restart/Fold, субпиксельный сдвиг,
//!    hot/cold/static дефекты, `SignedBelowBlack` и пересвет.
//! 2. Прямой путь `RAW10`/`RAW16` → `FusedDenoiser::record_from_raw` (`CellImageDn` + AWB) →
//!    `ViewfinderIsp::record_from_cleaned_mosaic` против `ViewfinderFrontPass` + `FusedDenoiser` (`FloatPlane`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_arguments,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use denoise_model::anchored::{AlignmentReference, AnchorFrameTracker};
use denoise_model::clip::{ClipLevel, SaturationLevel};
use denoise_model::hot_pixels::{HotPixelParams, StaticDefectMap};
use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use denoise_model::spatial::SpatialParams;
use denoise_model::{
    BayerLayout, FrameAlignment, FrameFacts, FusedReferenceConfig, FusedSpatialMode, MemoryLedger, MosaicColour,
    NoiseCheckParams, PlaneGeometry, PlaneOrigin, TemporalParams, run_fused_reference_frame,
};
use denoise_vulkan::{FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile, FusedRawConfig, FusedRawFrame};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::raw_mosaic_preview::synthetic::{SyntheticRaw10, SyntheticRaw16};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::cfa::BayerPattern;
use isp_model::statistics::{AwbStatisticsSettings, TileGrid};
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStagePlanes, MosaicStageSlot, StreamGeneration};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, IspStage, IspStageSet, LargestMosaicConfig, OutputAllocation, ViewfinderCleanedFrame,
    ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry, ViewfinderIsp,
    ViewfinderIspConfig,
};
use support::{exposure, noise_model, shift, thresholds};

const ANCHORED_TMU_OUT_ABS_TOL: f32 = 0.008;

fn make_frame_values(width: u32, height: u32, seed: u64, dx_shift: f32, hot_pixel_at: Option<(u32, u32)>) -> Vec<f32> {
    let mut rng = support::Noise::new(seed);
    let mut out = vec![0.0_f32; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) as usize;
            let base = if x < 8 {
                -0.04
            } else if x >= width - 10 && y >= height - 8 {
                1.0
            } else {
                let fx = (x as f32 + dx_shift) / width as f32;
                let fy = y as f32 / height as f32;
                0.08 + 0.35 * fx + 0.2 * fy
            };
            let sigma = (0.0015_f64 * f64::from(base.max(0.0)) + 6.0e-5).sqrt();
            let noisy = base + (sigma * rng.gaussian()) as f32;
            out[idx] = if x >= width - 10 && y >= height - 8 { 1.0 } else { noisy };
        }
    }
    if let Some((hx, hy)) = hot_pixel_at {
        out[(hy * width + hx) as usize] = 0.92;
    }
    out
}

#[test]
fn mosaic_stage_parity_matches_cpu_fused_reference_across_modes_and_cfa() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let (width, height) = (64_u32, 48_u32);
    let extent = vk::Extent2D { width, height };
    let pattern = BayerPattern::RGGB;
    let layout = BayerLayout::Rggb;
    let geom = PlaneGeometry::new(PixelSize::new(width, height), PlaneOrigin { left: 0, top: 0 }, layout).unwrap();
    let model = noise_model();
    let noise = thresholds(model);

    let params_isp = support::isp_params(pattern);
    let wb = params_isp.white_balance.as_array();
    let gain_vec: Vec<f32> = (0..height)
        .flat_map(|y| {
            (0..width).map(move |x| match geom.colour_at(x, y) {
                MosaicColour::Red => wb[0],
                MosaicColour::GreenOnRedRow | MosaicColour::GreenOnBlueRow => wb[1],
                MosaicColour::Blue => wb[2],
            })
        })
        .collect();
    let gains = denoise_model::GainPlane::new(geom, &gain_vec).unwrap();
    let clip = denoise_model::ClipPlane::uniform(geom, ClipLevel::new(1.0).unwrap());
    let meaning = support::DetachedMeaning::new(&context, pattern, extent);

    let defect_map = StaticDefectMap::new("cam_test", PixelSize::new(width, height), vec![(12, 12)]).unwrap();
    let hot_params = HotPixelParams::default();
    let temporal_knobs = NoiseCheckParams::default();
    let spatial_params = SpatialParams::default();

    let mut cases: Vec<(HistorySampler, FusedSpatialMode)> = FusedSpatialMode::ALL
        .into_iter()
        .map(|mode| (HistorySampler::CatmullRom, mode))
        .collect();
    cases.extend([
        (HistorySampler::Bilinear, FusedSpatialMode::Off),
        (HistorySampler::Bilinear, FusedSpatialMode::Bilateral3x3),
        (HistorySampler::Bilinear, FusedSpatialMode::ChromaOnlyHalfRes3x3),
    ]);

    for (sampler, mode) in cases {
        let temporal_params = TemporalParams {
            limit: AccumulationLimit::new(16.0).unwrap(),
            sampler,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let mut denoiser = FusedDenoiser::new(
            &context,
            &FusedDenoiserConfig {
                extent,
                frame_slots: 2,
                hot_enabled: true,
                hot_params,
                static_defect_map: Some(defect_map.clone()),
                temporal_knobs,
                temporal_params,
                spatial_mode: mode,
                spatial_params,
                raw_support: None,
                pipeline_profile: FusedPipelineProfile::All,
            },
        )
        .unwrap();

        let plane = DeviceBuffer::new(&context, u64::from(width) * u64::from(height) * 4).unwrap();
        let mut ref_ledger = MemoryLedger::new();
        let mut ref_tracker = AnchorFrameTracker::new();
        let mut ref_memory: Option<denoise_model::anchored::AnchoredMemory> = None;

        let frames = [
            (1_u64, FrameAlignment::AssumedStatic, 0.0_f32, 0x101_u64),
            (2_u64, shift(0.0, 0.0), 0.0_f32, 0x202_u64),
            (3_u64, shift(1.5, 0.5), 1.5_f32, 0x303_u64),
        ];

        for (seq, alignment, dx_scene, seed) in frames {
            let input_vals = make_frame_values(width, height, seed, dx_scene, Some((16, 16)));
            plane.upload_blocking(&support::floats_to_bytes(&input_vals)).unwrap();

            let facts_gpu = denoise_vulkan::TemporalFrameFacts {
                stream: support::stream(),
                sequence: FrameSequence(seq),
                noise,
                alignment: alignment.clone(),
                alignment_reference: AlignmentReference::PreviousFrame,
                exposure: exposure(100),
            };
            denoiser.prepare_frame(&facts_gpu);

            let stage_frame = MosaicStageFrame {
                planes: MosaicStagePlanes::InPlace { mosaic: &plane },
                extent,
                pattern,
                frame_slot: 0,
                stream: StreamGeneration(1),
                sequence: seq,
                meaning: &meaning.meaning,
            };
            run_one_shot_blocking(&context, |cmd| {
                denoiser.check(&stage_frame).unwrap();
                denoiser
                    .record(cmd, &stage_frame)
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
            })
            .unwrap();
            denoiser.release_slot_after_fence(0).unwrap();

            let gpu_out = support::bytes_to_floats(&plane.read_back_blocking().unwrap());
            assert!(
                gpu_out.iter().all(|v| v.is_finite()),
                "NaN/Inf в режиме {mode:?} на кадре {seq}"
            );
            assert!(
                gpu_out[(16 * width + 16) as usize] < 0.35,
                "горячий пиксель остался в {mode:?} кадре {seq}: {}",
                gpu_out[(16 * width + 16) as usize]
            );
            assert!(
                gpu_out[(12 * width + 12) as usize] < 0.35,
                "статический дефект остался в {mode:?} кадре {seq}"
            );
            assert!(
                (gpu_out[((height - 2) * width + (width - 2)) as usize] - 1.0).abs() < 1e-3,
                "пересвет должен сохраняться"
            );
            assert!(
                gpu_out[(10 * width + 2) as usize] < -0.005,
                "SignedBelowBlack потерян: {}",
                gpu_out[(10 * width + 2) as usize]
            );

            let cpu_input_plane = denoise_model::MosaicPlane::new(geom, input_vals).unwrap();
            let stream_key = support::stream();
            let cpu_facts = FrameFacts {
                stream: &stream_key,
                sequence: FrameSequence(seq),
                noise: &noise,
                alignment: &alignment,
                exposure: exposure(100),
            };
            let decision = ref_ledger.decide(&cpu_facts, temporal_params.alignment_tolerance);
            let cpu_res = run_fused_reference_frame(
                &denoise_model::driver::FrameInput {
                    mosaic: &cpu_input_plane,
                    gains: &gains,
                    clip: &clip,
                },
                &noise,
                ref_memory.as_ref(),
                &mut ref_tracker,
                &decision,
                AlignmentReference::PreviousFrame,
                &FusedReferenceConfig {
                    spatial_mode: mode,
                    hot_enabled: true,
                    hot_params: &hot_params,
                    static_map: Some(&defect_map),
                    temporal_knobs: &temporal_knobs,
                    temporal_params: &temporal_params,
                    spatial_params: &spatial_params,
                    quantize_f16: true,
                },
            )
            .unwrap();

            let mut max_abs = 0.0_f32;
            let mut max_idx = 0_usize;
            for (i, (g, c)) in gpu_out.iter().zip(cpu_res.output.values().iter()).enumerate() {
                let d = (g - c).abs();
                if d > max_abs {
                    max_abs = d;
                    max_idx = i;
                }
            }
            assert!(
                max_abs <= ANCHORED_TMU_OUT_ABS_TOL,
                "mode={mode:?} seq={seq} max_abs={max_abs} at {max_idx} (gpu={}, cpu={})",
                gpu_out[max_idx],
                cpu_res.output.values()[max_idx]
            );

            if seq == 3 {
                let counts_gpu = denoiser
                    .latest_frame_counts()
                    .unwrap()
                    .read_bytes_blocking(StorageImagePreviousUse::SampledRead(ConsumerStage::Compute))
                    .unwrap();
                assert_eq!(counts_gpu, cpu_res.frame_counts, "frame_counts для mode={mode:?}");
            }
            ref_memory = Some(cpu_res.memory);
        }
        drop(denoiser);
        drop(plane);
    }

    drop(meaning);
    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn raw_path_cell_image_matches_front_pass_plus_fused_and_drives_viewfinder_isp() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let (buf_w, buf_h) = (72_u32, 56_u32);
    let valid_area = PixelRect {
        left: 4,
        top: 2,
        size: PixelSize::new(64, 48),
    };
    let crop = PixelRect {
        left: 10,
        top: 6,
        size: PixelSize::new(48, 36),
    };
    let pattern = BayerPattern::RGGB;
    let model = noise_model();
    let noise = thresholds(model);

    let mut isp_config = ViewfinderIspConfig {
        largest_mosaic: LargestMosaicConfig {
            width: 128,
            height: 128,
        },
        ..ViewfinderIspConfig::default()
    };
    isp_config.awb_statistics = AwbStatisticsSettings {
        grid: TileGrid { columns: 4, rows: 3 },
        ..AwbStatisticsSettings::default()
    };
    let mut params = support::isp_params(pattern);
    params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;

    let make_raw_samples = |seed: u64| -> Vec<u16> {
        let mut rng = support::Noise::new(seed);
        let mut s = vec![0_u16; (buf_w * buf_h) as usize];
        for y in 0..buf_h {
            for x in 0..buf_w {
                let idx = (y * buf_w + x) as usize;
                let base = if x < 12 {
                    48.0
                } else {
                    120.0 + 400.0 * (x as f64 / buf_w as f64) + 200.0 * (y as f64 / buf_h as f64)
                };
                s[idx] = (base + 8.0 * rng.gaussian()).round().clamp(0.0, 1023.0) as u16;
            }
        }
        s[(18 * buf_w + 18) as usize] = 1020;
        s
    };

    for is_raw10 in [false, true] {
        let valid_extent = vk::Extent2D {
            width: valid_area.size.width,
            height: valid_area.size.height,
        };
        let temporal_params = TemporalParams {
            limit: AccumulationLimit::new(16.0).unwrap(),
            sampler: HistorySampler::CatmullRom,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        };
        let fused_cfg = |raw_support: Option<FusedRawConfig>| FusedDenoiserConfig {
            extent: valid_extent,
            frame_slots: 2,
            hot_enabled: true,
            hot_params: HotPixelParams::default(),
            static_defect_map: None,
            temporal_knobs: NoiseCheckParams::default(),
            temporal_params,
            spatial_mode: FusedSpatialMode::Bilateral5x5,
            spatial_params: SpatialParams::default(),
            raw_support,
            pipeline_profile: FusedPipelineProfile::All,
        };

        let raw_cfg = FusedRawConfig {
            awb_statistics: isp_config.awb_statistics,
            lens_shading_map: isp_config.lens_shading_map,
            largest_mosaic: isp_config.largest_mosaic,
        };
        let mut fused_raw = FusedDenoiser::new(&context, &fused_cfg(Some(raw_cfg))).unwrap();
        let mut fused_plane = FusedDenoiser::new(&context, &fused_cfg(None)).unwrap();
        let mut front = ViewfinderFrontPass::new(
            &context,
            &ViewfinderFrontPassConfig {
                frame_slots: isp_config.frame_slots,
                awb_statistics: isp_config.awb_statistics,
                lens_shading_map: isp_config.lens_shading_map,
                largest_mosaic: isp_config.largest_mosaic,
                ..ViewfinderFrontPassConfig::default()
            },
        )
        .unwrap();
        let mut isp_from_raw = ViewfinderIsp::new(&context, &isp_config).unwrap();
        let mut isp_from_split = ViewfinderIsp::new(&context, &isp_config).unwrap();

        let geometry = ViewfinderGeometry {
            valid_area,
            crop,
            sensor_orientation: SensorOrientation::Degrees0,
            allocation: OutputAllocation::Exact,
        };
        let vf_stages = IspStageSet::ALL.without(IspStage::AwbStatistics);

        for seq in 1_u64..=2 {
            let samples = make_raw_samples(1000 + seq);
            let _holder16;
            let _holder10;
            let source: MosaicSource = if !is_raw10 {
                _holder16 = SyntheticRaw16::new(&context, buf_w, buf_h, &samples).unwrap();
                _holder16.source()
            } else {
                let stride = buf_w * 5 / 4 + 8;
                let mut packed = vec![0_u8; (stride * buf_h) as usize];
                for y in 0..buf_h {
                    for x4 in 0..(buf_w / 4) {
                        let base_px = (y * buf_w + x4 * 4) as usize;
                        let base_b = (y * stride + x4 * 5) as usize;
                        let p = [
                            samples[base_px],
                            samples[base_px + 1],
                            samples[base_px + 2],
                            samples[base_px + 3],
                        ];
                        for i in 0..4 {
                            packed[base_b + i] = (p[i] >> 2) as u8;
                        }
                        packed[base_b + 4] =
                            ((p[0] & 3) | ((p[1] & 3) << 2) | ((p[2] & 3) << 4) | ((p[3] & 3) << 6)) as u8;
                    }
                }
                _holder10 = SyntheticRaw10::new(&context, buf_w, buf_h, stride, &packed).unwrap();
                _holder10.source()
            };

            let facts = denoise_vulkan::TemporalFrameFacts {
                stream: support::stream(),
                sequence: FrameSequence(seq),
                noise,
                alignment: if seq == 1 {
                    FrameAlignment::AssumedStatic
                } else {
                    shift(0.0, 0.0)
                },
                alignment_reference: AlignmentReference::PreviousFrame,
                exposure: exposure(100),
            };

            fused_raw.prepare_frame(&facts);
            run_one_shot_blocking(&context, |cmd| {
                source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
                let cleaned = fused_raw
                    .record_from_raw(
                        cmd,
                        &FusedRawFrame {
                            source: &source,
                            params: &params,
                            geometry,
                            awb_mode: FrontPassAwbMode::Compute,
                            frame_slot: 0,
                            stream: StreamGeneration(1),
                            sequence: seq,
                        },
                    )
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
                isp_from_raw
                    .record_from_cleaned_mosaic(
                        cmd,
                        &ViewfinderCleanedFrame {
                            mosaic: cleaned,
                            expected_stream: StreamGeneration(1),
                            params: &params,
                            geometry,
                            display_color_space: DisplayColorSpace::Srgb,
                            stages: vf_stages,
                            frame: BackdropFrameNumber(seq),
                            frame_slot: 0,
                            reader: ConsumerStage::Fragment,
                        },
                    )
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
                source.record_release_for(&context, cmd, ConsumerStage::Compute);
                Ok(())
            })
            .unwrap();
            let raw_report = fused_raw.collect_raw_slot(0).unwrap();
            isp_from_raw.collect(0).unwrap();

            fused_plane.prepare_frame(&facts);
            run_one_shot_blocking(&context, |cmd| {
                source.record_acquire_for(&context, cmd, ConsumerStage::Compute);
                let cleaned = front
                    .record_with_mosaic_stage(
                        cmd,
                        &ViewfinderFrontFrame {
                            source: &source,
                            params: &params,
                            geometry,
                            awb_mode: FrontPassAwbMode::Compute,
                            frame_slot: 0,
                            stream: StreamGeneration(1),
                            sequence: seq,
                        },
                        MosaicStageSlot::Stage(&mut fused_plane),
                    )
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
                isp_from_split
                    .record_from_cleaned_mosaic(
                        cmd,
                        &ViewfinderCleanedFrame {
                            mosaic: cleaned,
                            expected_stream: StreamGeneration(1),
                            params: &params,
                            geometry,
                            display_color_space: DisplayColorSpace::Srgb,
                            stages: vf_stages,
                            frame: BackdropFrameNumber(seq),
                            frame_slot: 0,
                            reader: ConsumerStage::Fragment,
                        },
                    )
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
                source.record_release_for(&context, cmd, ConsumerStage::Compute);
                Ok(())
            })
            .unwrap();
            let front_report = front.collect(0).unwrap();
            fused_plane.release_slot_after_fence(0).unwrap();
            isp_from_split.collect(0).unwrap();

            assert_eq!(
                raw_report.awb_statistics, front_report.awb_statistics,
                "is_raw10={is_raw10} seq={seq}"
            );

            let CleanedMosaic::Ready(cell_ready) = fused_raw.current_cleaned_mosaic() else {
                panic!("ожидалась Ready ячейковая мозаика");
            };
            let cell_img = match cell_ready.storage {
                CleanedMosaicStorage::CellImageDn(c) => c,
                _ => panic!("ожидалось CellImageDn"),
            };
            let cell_texels = read_storage_image_rgba(
                cell_img.image(),
                StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
            )
            .unwrap();
            assert!(
                cell_texels.iter().flat_map(|p| p.iter()).any(|&v| v < 0.0),
                "в CellImageDn обязаны сохраняться отрицательные DN (is_raw10={is_raw10}, seq={seq})"
            );

            let a = isp_from_raw.image().unwrap();
            let b = isp_from_split.image().unwrap();
            let pa = read_storage_image_rgba(a.storage_image(), a.current_use()).unwrap();
            let pb = read_storage_image_rgba(b.storage_image(), b.current_use()).unwrap();
            let max_vf_diff = pa
                .iter()
                .zip(pb.iter())
                .flat_map(|(x, y)| (0..3).map(move |c| (x[c] - y[c]).abs()))
                .fold(0.0_f32, f32::max);
            assert!(
                max_vf_diff <= 0.005,
                "Viewfinder output RAW vs split mismatch: {max_vf_diff} (is_raw10={is_raw10}, seq={seq})"
            );
        }

        drop((isp_from_split, isp_from_raw, front, fused_plane, fused_raw));
    }

    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
