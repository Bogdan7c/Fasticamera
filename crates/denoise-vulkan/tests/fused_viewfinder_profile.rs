//! Профиль `FusedPipelineProfile::ViewfinderRaw` (18 пайплайнов, бит-в-бит паритет с `All`
//! и честный отказ неподдерживаемых путей) + байпас `Unavailable` модели шума с сохранением AWB.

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
use camera_contract::viewfinder_crop::ViewfinderCrop;
use denoise_model::anchored::AlignmentReference;
use denoise_model::clip::SaturationLevel;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use denoise_model::spatial::SpatialParams;
use denoise_model::{
    FrameAlignment, FusedSpatialMode, NoiseCheckParams, NoiseThresholds, RestartReason, TemporalParams,
};
use denoise_vulkan::{
    FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile, FusedRawConfig, FusedRawFrame,
    TemporalFrameFacts,
};
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::live_objects::LiveObjectKind;
use isp_model::cfa::BayerPattern;
use isp_model::statistics::{AwbStatisticsSettings, TileGrid};
use isp_vulkan::lens_shading_map::LensShadingMapLimits;
use isp_vulkan::quality::{MosaicStage, MosaicStageFrame, MosaicStagePlanes, StreamGeneration};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, LargestMosaicConfig, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderGeometry,
};
use noise_model::NoModelReason;
use support::preview_raw::{make_raw10_padded, read_cell_dn_as_mosaic, synthetic_raw_frame};
use support::{exposure, noise_model, shift, thresholds};

#[test]
fn viewfinder_raw_profile_builds_18_pipelines_matches_all_and_refuses_unsupported_paths() {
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
    let crop = ViewfinderCrop::FULL_SENSOR;
    let plan = PreviewGridPlan::resolve(
        valid_area,
        &crop,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: vk::Extent2D { width: 45, height: 100 },
        },
    )
    .unwrap();
    let capacity_extent = vk::Extent2D {
        width: plan.capacity_cells.width * 2,
        height: plan.capacity_cells.height * 2,
    };

    let make_cfg = |profile: FusedPipelineProfile, raw_support| FusedDenoiserConfig {
        extent: capacity_extent,
        frame_slots: 2,
        hot_enabled: true,
        hot_params: HotPixelParams::default(),
        static_defect_map: None,
        temporal_knobs: NoiseCheckParams::default(),
        temporal_params: TemporalParams {
            limit: AccumulationLimit::new(8.0).unwrap(),
            sampler: HistorySampler::CatmullRom,
            saturation: SaturationLevel::DEFAULT,
            alignment_tolerance: AlignmentTolerance::DEFAULT,
        },
        spatial_mode: FusedSpatialMode::Bilateral5x5,
        spatial_params: SpatialParams::default(),
        raw_support,
        pipeline_profile: profile,
    };

    assert!(FusedDenoiser::new(&context, &make_cfg(FusedPipelineProfile::ViewfinderRaw, None)).is_err());
    assert_eq!(context.live_objects(), baseline);

    let raw_cfg = FusedRawConfig {
        awb_statistics: AwbStatisticsSettings {
            grid: TileGrid { columns: 4, rows: 3 },
            ..AwbStatisticsSettings::default()
        },
        lens_shading_map: LensShadingMapLimits::default(),
        largest_mosaic: LargestMosaicConfig {
            width: src_w,
            height: src_h,
        },
    };
    let mut gpu_all = FusedDenoiser::new(&context, &make_cfg(FusedPipelineProfile::All, Some(raw_cfg))).unwrap();
    let pipelines_all =
        context.live_objects().count(LiveObjectKind::Pipeline) - baseline.count(LiveObjectKind::Pipeline);
    assert_eq!(pipelines_all, 32, "профиль All с raw_support");

    let before_vf = context.live_objects().count(LiveObjectKind::Pipeline);
    let mut gpu_vf =
        FusedDenoiser::new(&context, &make_cfg(FusedPipelineProfile::ViewfinderRaw, Some(raw_cfg))).unwrap();
    let pipelines_vf = context.live_objects().count(LiveObjectKind::Pipeline) - before_vf;
    assert_eq!(
        pipelines_vf, 18,
        "профиль ViewfinderRaw должен создавать ровно 18 пайплайнов"
    );

    let meaning = support::DetachedMeaning::new(&context, BayerPattern::BGGR, capacity_extent);
    let plane_buf = DeviceBuffer::new(&context, u64::from(capacity_extent.width * capacity_extent.height * 4)).unwrap();
    gpu_vf.prepare_frame(&TemporalFrameFacts {
        stream: support::stream(),
        sequence: FrameSequence(1),
        noise: thresholds(noise_model()),
        alignment: FrameAlignment::AssumedStatic,
        alignment_reference: AlignmentReference::PreviousFrame,
        exposure: exposure(100),
    });
    let mosaic_frame = MosaicStageFrame {
        planes: MosaicStagePlanes::InPlace { mosaic: &plane_buf },
        meaning: &meaning.meaning,
        extent: capacity_extent,
        pattern: BayerPattern::BGGR,
        frame_slot: 0,
        stream: StreamGeneration(1),
        sequence: 1,
    };
    assert!(gpu_vf.check(&mosaic_frame).is_err());
    drop(plane_buf);
    drop(meaning);

    let mut params = support::isp_params(BayerPattern::RGGB);
    params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;
    let (raw_samples, _) = synthetic_raw_frame(src_w, src_h, &params, 101, 0.0);
    let raw10 = make_raw10_padded(&context, src_w, src_h, &raw_samples);
    let src = raw10.source();
    let geom = ViewfinderGeometry::from_crop(valid_area, &crop, SensorOrientation::Degrees90).unwrap();

    gpu_vf.set_spatial_mode(FusedSpatialMode::Bilateral3x3);
    gpu_vf.prepare_frame(&TemporalFrameFacts {
        stream: support::stream(),
        sequence: FrameSequence(1),
        noise: thresholds(noise_model()),
        alignment: FrameAlignment::AssumedStatic,
        alignment_reference: AlignmentReference::PreviousFrame,
        exposure: exposure(100),
    });
    let err_3x3 = run_one_shot_blocking(&context, |cmd| {
        gpu_vf
            .record_preview_raw(
                cmd,
                &FusedRawFrame {
                    source: &src,
                    params: &params,
                    geometry: geom,
                    awb_mode: FrontPassAwbMode::Skip,
                    frame_slot: 0,
                    stream: StreamGeneration(1),
                    sequence: 1,
                },
                &plan,
            )
            .map(|_| ())
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })
    });
    assert!(err_3x3.is_err());

    let mut seq = 10_u64;
    for mode in [FusedSpatialMode::Bilateral5x5, FusedSpatialMode::ChromaOnlyHalfRes] {
        gpu_all.set_spatial_mode(mode);
        gpu_vf.set_spatial_mode(mode);
        gpu_all.reset(denoise_model::MemoryResetCause::ModeChanged);
        gpu_vf.reset(denoise_model::MemoryResetCause::ModeChanged);

        for step in 0..3_u64 {
            seq += 1;
            let (samples, _) = synthetic_raw_frame(src_w, src_h, &params, seq * 37, step as f32 * 0.25);
            let raw_buf = make_raw10_padded(&context, src_w, src_h, &samples);
            let s = raw_buf.source();
            let alignment = if step == 0 {
                FrameAlignment::AssumedStatic
            } else {
                shift(0.25, 0.0)
            };
            let facts = TemporalFrameFacts {
                stream: support::stream(),
                sequence: FrameSequence(seq),
                noise: thresholds(noise_model()),
                alignment,
                alignment_reference: AlignmentReference::PreviousFrame,
                exposure: exposure(100),
            };
            let slot = (seq as usize) % 2;
            for gpu in [&mut gpu_all, &mut gpu_vf] {
                gpu.prepare_frame(&facts);
                run_one_shot_blocking(&context, |cmd| {
                    s.record_acquire_for(&context, cmd, ConsumerStage::Compute);
                    gpu.record_preview_raw(
                        cmd,
                        &FusedRawFrame {
                            source: &s,
                            params: &params,
                            geometry: geom,
                            awb_mode: FrontPassAwbMode::Skip,
                            frame_slot: slot,
                            stream: StreamGeneration(1),
                            sequence: seq,
                        },
                        &plan,
                    )
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
                    s.record_release_for(&context, cmd, ConsumerStage::Compute);
                    Ok(())
                })
                .unwrap();
                let _ = gpu.collect_raw_slot(slot).unwrap();
            }
            let out_extent = vk::Extent2D {
                width: plan.output_cells.width * 2,
                height: plan.output_cells.height * 2,
            };
            let a = read_cell_dn_as_mosaic(
                gpu_all.current_cleaned_mosaic(),
                out_extent,
                plan.cell_image_origin_in_valid,
            );
            let b = read_cell_dn_as_mosaic(
                gpu_vf.current_cleaned_mosaic(),
                out_extent,
                plan.cell_image_origin_in_valid,
            );
            let bits_a: Vec<u32> = a.into_iter().map(f32::to_bits).collect();
            let bits_b: Vec<u32> = b.into_iter().map(f32::to_bits).collect();
            assert_eq!(bits_a, bits_b, "{mode:?} step={step}: ViewfinderRaw != All");
        }
    }

    drop(raw10);
    drop(gpu_vf);
    drop(gpu_all);
    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn unavailable_noise_model_restarts_bypasses_and_preserves_awb_statistics() {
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
    let crop = ViewfinderCrop::FULL_SENSOR;
    let plan = PreviewGridPlan::resolve(
        valid_area,
        &crop,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: vk::Extent2D { width: 45, height: 100 },
        },
    )
    .unwrap();
    let capacity_extent = vk::Extent2D {
        width: plan.capacity_cells.width * 2,
        height: plan.capacity_cells.height * 2,
    };
    let mut gpu = FusedDenoiser::new(
        &context,
        &FusedDenoiserConfig {
            extent: capacity_extent,
            frame_slots: 2,
            hot_enabled: true,
            hot_params: HotPixelParams::default(),
            static_defect_map: None,
            temporal_knobs: NoiseCheckParams::default(),
            temporal_params: TemporalParams {
                limit: AccumulationLimit::new(8.0).unwrap(),
                sampler: HistorySampler::CatmullRom,
                saturation: SaturationLevel::DEFAULT,
                alignment_tolerance: AlignmentTolerance::DEFAULT,
            },
            spatial_mode: FusedSpatialMode::Bilateral5x5,
            spatial_params: SpatialParams::default(),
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
            pipeline_profile: FusedPipelineProfile::ViewfinderRaw,
        },
    )
    .unwrap();

    let mut params = support::isp_params(BayerPattern::RGGB);
    params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;
    let geom = ViewfinderGeometry::from_crop(valid_area, &crop, SensorOrientation::Degrees90).unwrap();
    let (samples, _) = synthetic_raw_frame(src_w, src_h, &params, 505, 0.0);
    let raw10 = make_raw10_padded(&context, src_w, src_h, &samples);
    let src = raw10.source();

    let unavail = NoModelReason::IsoOutsideTable { min: 100, max: 6400 };
    for (seq, noise) in [
        (1_u64, thresholds(noise_model())),
        (2_u64, NoiseThresholds::Unavailable(unavail)),
    ] {
        gpu.prepare_frame(&TemporalFrameFacts {
            stream: support::stream(),
            sequence: FrameSequence(seq),
            noise,
            alignment: FrameAlignment::AssumedStatic,
            alignment_reference: AlignmentReference::PreviousFrame,
            exposure: exposure(100),
        });
        let slot = (seq as usize) % 2;
        run_one_shot_blocking(&context, |cmd| {
            src.record_acquire_for(&context, cmd, ConsumerStage::Compute);
            gpu.record_preview_raw(
                cmd,
                &FusedRawFrame {
                    source: &src,
                    params: &params,
                    geometry: geom,
                    awb_mode: FrontPassAwbMode::Compute,
                    frame_slot: slot,
                    stream: StreamGeneration(1),
                    sequence: seq,
                },
                &plan,
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidState { what: e.to_string() })?;
            src.record_release_for(&context, cmd, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        let report = gpu.collect_raw_slot(slot).unwrap();
        let awb = report
            .awb_statistics
            .expect("AWB-статистика должна собираться и при Unavailable");
        assert!(!awb.tiles().is_empty(), "AWB tiles не должны быть пустыми");
        assert!(
            awb.tiles().iter().any(|t| t.sum_g > 0),
            "AWB зелёная сумма должна быть > 0"
        );
    }

    assert_eq!(
        gpu.last_outcome(),
        &FusedOutcome::Restarted {
            reason: RestartReason::NoNoiseModel(unavail),
            hot_enabled: true,
            spatial_mode: FusedSpatialMode::Off,
        }
    );

    drop(raw10);
    drop(gpu);
    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
