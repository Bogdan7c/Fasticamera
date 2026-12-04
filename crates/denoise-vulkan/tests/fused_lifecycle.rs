//! GPU-тесты жизненного цикла `FusedDenoiser`:
//! 1. Живое переключение `set_spatial_mode` (`Off -> Bilateral5x5 -> ChromaOnlyHalfRes -> Off`)
//!    НЕ сбрасывает временную память и НЕ компилирует пайплайны.
//! 2. Откат `note_frame_not_submitted()` на кадрах `Restart` и `Fold` восстанавливает учёт, трекер и
//!    состояние `CleanedMosaic` (`Absent` / `NotReady` / `StreamMismatch`), 0 ошибок VVL и 0 утечек.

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
use denoise_model::anchored::AlignmentReference;
use denoise_model::clip::SaturationLevel;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use denoise_model::spatial::SpatialParams;
use denoise_model::{FrameAlignment, FusedSpatialMode, MemoryResetCause, NoiseCheckParams, TemporalParams};
use denoise_vulkan::{
    FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile, FusedRawConfig, FusedRawFrame,
};
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::live_objects::LiveObjectKind;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::cfa::BayerPattern;
use isp_vulkan::normalized_plane::{CleanedMosaic, NormalizedPlaneError};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{FrontPassAwbMode, LargestMosaicConfig, OutputAllocation, ViewfinderGeometry};
use support::{exposure, noise_model, shift, thresholds};

#[test]
fn live_spatial_mode_switch_preserves_memory_and_creates_no_pipelines() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let (width, height) = (64_u32, 48_u32);
    let extent = vk::Extent2D { width, height };
    let raw_cfg = FusedRawConfig {
        largest_mosaic: LargestMosaicConfig {
            width: 128,
            height: 128,
        },
        ..FusedRawConfig::default()
    };
    let mut fused = FusedDenoiser::new(
        &context,
        &FusedDenoiserConfig {
            extent,
            frame_slots: 2,
            hot_enabled: true,
            hot_params: HotPixelParams::default(),
            static_defect_map: None,
            temporal_knobs: NoiseCheckParams::default(),
            temporal_params: TemporalParams {
                limit: AccumulationLimit::new(16.0).unwrap(),
                sampler: HistorySampler::CatmullRom,
                saturation: SaturationLevel::DEFAULT,
                alignment_tolerance: AlignmentTolerance::DEFAULT,
            },
            spatial_mode: FusedSpatialMode::Off,
            spatial_params: SpatialParams::default(),
            raw_support: Some(raw_cfg),
            pipeline_profile: FusedPipelineProfile::All,
        },
    )
    .unwrap();
    let pipelines_after_new = context.live_objects().count(LiveObjectKind::Pipeline);
    let model = noise_model();
    let noise = thresholds(model);
    let mut params = support::isp_params(BayerPattern::RGGB);
    params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;
    let geometry = ViewfinderGeometry {
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(width, height),
        },
        crop: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(width, height),
        },
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    let raw_data = vec![320_u16; (width * height) as usize];
    let raw_src = SyntheticRaw16::new(&context, width, height, &raw_data).unwrap();
    let src = raw_src.source();

    let modes = [
        FusedSpatialMode::Off,
        FusedSpatialMode::Bilateral5x5,
        FusedSpatialMode::ChromaOnlyHalfRes,
        FusedSpatialMode::Bilateral3x3,
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        FusedSpatialMode::Off,
    ];
    for (idx, &mode) in modes.iter().enumerate() {
        let seq = (idx + 1) as u64;
        fused.set_spatial_mode(mode);
        fused.prepare_frame(&denoise_vulkan::TemporalFrameFacts {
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
        });
        run_one_shot_blocking(&context, |cmd| {
            src.record_acquire_for(&context, cmd, ConsumerStage::Compute);
            fused
                .record_from_raw(
                    cmd,
                    &FusedRawFrame {
                        source: &src,
                        params: &params,
                        geometry,
                        awb_mode: FrontPassAwbMode::Skip,
                        frame_slot: 0,
                        stream: StreamGeneration(1),
                        sequence: seq,
                    },
                )
                .map_err(|e| GpuError::InvalidState { what: e.to_string() })?;
            src.record_release_for(&context, cmd, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        fused.collect_raw_slot(0).unwrap();
        assert_eq!(
            context.live_objects().count(LiveObjectKind::Pipeline),
            pipelines_after_new
        );
    }

    assert_eq!(fused.accounting().total_restarts(), 1);
    let counts = fused
        .latest_frame_counts()
        .unwrap()
        .read_bytes_blocking(StorageImagePreviousUse::SampledRead(ConsumerStage::Compute))
        .unwrap();
    assert!(counts.iter().any(|&b| (b & 0x7f) >= 7));

    drop((raw_src, src, fused));
    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn rollback_and_cleaned_mosaic_states_on_raw_path() {
    let Some(context) = support::gpu_context_or_skip() else {
        return;
    };
    let baseline = context.live_objects();
    let (width, height) = (64_u32, 48_u32);
    let extent = vk::Extent2D { width, height };
    let mut fused = FusedDenoiser::new(
        &context,
        &FusedDenoiserConfig {
            extent,
            frame_slots: 2,
            hot_enabled: true,
            hot_params: HotPixelParams::default(),
            static_defect_map: None,
            temporal_knobs: NoiseCheckParams::default(),
            temporal_params: TemporalParams {
                limit: AccumulationLimit::new(16.0).unwrap(),
                sampler: HistorySampler::CatmullRom,
                saturation: SaturationLevel::DEFAULT,
                alignment_tolerance: AlignmentTolerance::DEFAULT,
            },
            spatial_mode: FusedSpatialMode::Bilateral5x5,
            spatial_params: SpatialParams::default(),
            raw_support: Some(FusedRawConfig {
                largest_mosaic: LargestMosaicConfig {
                    width: 128,
                    height: 128,
                },
                ..FusedRawConfig::default()
            }),
            pipeline_profile: FusedPipelineProfile::All,
        },
    )
    .unwrap();

    assert!(matches!(fused.current_cleaned_mosaic(), CleanedMosaic::Absent));
    let model = noise_model();
    let noise = thresholds(model);
    let mut params = support::isp_params(BayerPattern::RGGB);
    params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;
    let geometry = ViewfinderGeometry {
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(width, height),
        },
        crop: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(width, height),
        },
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    let raw_src = SyntheticRaw16::new(&context, width, height, &vec![400_u16; (width * height) as usize]).unwrap();
    let src = raw_src.source();

    let run_raw = |fused: &mut FusedDenoiser, seq: u64, align: FrameAlignment, submit: bool| {
        fused.prepare_frame(&denoise_vulkan::TemporalFrameFacts {
            stream: support::stream(),
            sequence: FrameSequence(seq),
            noise,
            alignment: align,
            alignment_reference: AlignmentReference::PreviousFrame,
            exposure: exposure(100),
        });
        let res = run_one_shot_blocking(&context, |cmd| {
            src.record_acquire_for(&context, cmd, ConsumerStage::Compute);
            fused
                .record_from_raw(
                    cmd,
                    &FusedRawFrame {
                        source: &src,
                        params: &params,
                        geometry,
                        awb_mode: FrontPassAwbMode::Skip,
                        frame_slot: 0,
                        stream: StreamGeneration(1),
                        sequence: seq,
                    },
                )
                .map_err(|e| GpuError::InvalidState { what: e.to_string() })?;
            src.record_release_for(&context, cmd, ConsumerStage::Compute);
            if submit {
                Ok(())
            } else {
                Err(GpuError::InvalidState {
                    what: "отмена сабмита".to_owned(),
                })
            }
        });
        fused.collect_raw_slot(0).unwrap();
        res
    };

    assert!(run_raw(&mut fused, 1, FrameAlignment::AssumedStatic, false).is_err());
    fused.note_frame_not_submitted();
    assert!(matches!(fused.current_cleaned_mosaic(), CleanedMosaic::Absent));
    assert_eq!(fused.accounting().total_restarts(), 0);
    assert_eq!(fused.last_outcome(), &FusedOutcome::NoFrameYet);

    run_raw(&mut fused, 1, FrameAlignment::AssumedStatic, true).unwrap();
    assert!(matches!(fused.current_cleaned_mosaic(), CleanedMosaic::Ready(_)));
    assert!(run_raw(&mut fused, 2, shift(1.0, 0.0), false).is_err());
    fused.note_frame_not_submitted();
    assert!(matches!(fused.last_outcome(), FusedOutcome::Restarted { .. }));
    assert_eq!(fused.accounting().total_restarts(), 1);

    run_raw(&mut fused, 2, shift(0.0, 0.0), true).unwrap();
    assert!(matches!(fused.last_outcome(), FusedOutcome::Folded { .. }));
    assert!(matches!(
        fused
            .current_cleaned_mosaic()
            .resolve_storage_for_stream(StreamGeneration(99)),
        Err(NormalizedPlaneError::StreamMismatch { .. })
    ));
    fused.reset(MemoryResetCause::Seek);
    assert!(matches!(fused.current_cleaned_mosaic(), CleanedMosaic::NotReady));

    drop((raw_src, src, fused));
    support::assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
