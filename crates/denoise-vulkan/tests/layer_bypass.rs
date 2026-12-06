//! GPU-тесты независимого включения/отключения слоёв `FusedDenoiser` (`HotPixels`, `Temporal CR5`, `Spatial`)
//! и живого переключения `Temporal On → Off → On` без перекомпиляции шейдеров (сессия 10c, `DN113`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};

use ash::vk;
use denoise_model::anchored::AlignmentReference;
use denoise_model::clip::SaturationLevel;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use denoise_model::spatial::SpatialParams;
use denoise_model::{ActiveDenoiseLayers, FusedSpatialMode, LayerState, NoiseCheckParams, TemporalParams};
use denoise_vulkan::{
    FusedDenoiser, FusedDenoiserConfig, FusedOutcome, FusedPipelineProfile, FusedRawConfig, FusedRawFrame,
    InlineAlignPatch, InlineAlignmentStage, TemporalFrameFacts,
};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use isp_model::cfa::BayerPattern;
use isp_model::demosaic::DemosaicMethod;
use isp_model::statistics::{AwbStatisticsSettings, TileGrid};
use isp_vulkan::lens_shading_map::LensShadingMapLimits;
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{FrontPassAwbMode, LargestMosaicConfig, OutputAllocation, ViewfinderGeometry};
use support::preview_raw::{read_cell_dn_as_mosaic, synthetic_raw_frame};
use support::{
    assert_no_validation_errors, exposure, gpu_context_or_skip, isp_params, noise_model, shift, stream, thresholds,
};

fn preview_params() -> isp_model::params::IspParams {
    let mut params = isp_params(BayerPattern::BGGR);
    params.demosaic = DemosaicMethod::Preview;
    params
}

fn make_denoiser(context: &gpu_vulkan::context::GpuContext, width: u32, height: u32) -> FusedDenoiser {
    let cfg = FusedDenoiserConfig {
        extent: vk::Extent2D { width, height },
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
        spatial_mode: FusedSpatialMode::ChromaOnlyHalfRes3x3,
        spatial_params: SpatialParams::default(),
        raw_support: Some(FusedRawConfig {
            awb_statistics: AwbStatisticsSettings {
                grid: TileGrid { columns: 4, rows: 3 },
                ..AwbStatisticsSettings::default()
            },
            lens_shading_map: LensShadingMapLimits::default(),
            largest_mosaic: LargestMosaicConfig { width, height },
        }),
        pipeline_profile: FusedPipelineProfile::ViewfinderRaw,
    };
    FusedDenoiser::new(context, &cfg).unwrap()
}

fn mean_abs_diff(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.len() as f32
}

#[test]
fn layer_toggles_isolate_hot_temporal_and_spatial_without_inline_leak_or_vvl() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (width, height) = (64_u32, 48_u32);
    let extent = vk::Extent2D { width, height };
    let params = preview_params();
    let noise = thresholds(noise_model());
    let valid_area = camera_contract::geometry::PixelRect {
        left: 0,
        top: 0,
        size: camera_contract::geometry::PixelSize::new(width, height),
    };
    let geometry = ViewfinderGeometry {
        valid_area,
        crop: valid_area,
        sensor_orientation: camera_contract::geometry::SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };

    let (mut samples_f1, _) = synthetic_raw_frame(width, height, &params, 101, 0.0);
    // Вставляем явный горячий пиксель на (20, 20)
    let hot_idx = 20 * width as usize + 20;
    samples_f1[hot_idx] = 1020;
    let (samples_f2, _) = synthetic_raw_frame(width, height, &params, 202, 0.0);

    let raw_f1 = SyntheticRaw16::new(&context, width, height, &samples_f1).unwrap();
    let raw_f2 = SyntheticRaw16::new(&context, width, height, &samples_f2).unwrap();

    let mut denoiser = make_denoiser(&context, width, height);
    let hook_calls = AtomicUsize::new(0);

    let run_frame = |denoiser: &mut FusedDenoiser, seq: u64, raw: &SyntheticRaw16| -> Vec<f32> {
        denoiser.prepare_frame(&TemporalFrameFacts {
            stream: stream(),
            sequence: camera_contract::frame_passport::FrameSequence(seq),
            exposure: exposure(100),
            alignment: shift(0.0, 0.0),
            alignment_reference: AlignmentReference::PreviousFrame,
            noise,
        });
        let source = raw.source();
        let raw_frame = FusedRawFrame {
            source: &source,
            params: &params,
            geometry,
            awb_mode: FrontPassAwbMode::Skip,
            frame_slot: (seq as usize) % 2,
            stream: StreamGeneration(1),
            sequence: seq,
        };
        run_one_shot_blocking(&context, |cb| {
            source.record_acquire_for(&context, cb, ConsumerStage::Compute);
            let mut hook = |_stage: &InlineAlignmentStage| {
                hook_calls.fetch_add(1, Ordering::Relaxed);
                Ok(InlineAlignPatch::Unchanged)
            };
            denoiser
                .record_from_raw_with_alignment(cb, &raw_frame, Some(&mut hook))
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidArgument { what: e.to_string() })?;
            source.record_release_for(&context, cb, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        assert_no_validation_errors(&context);
        let report = denoiser.collect_raw_slot((seq as usize) % 2).unwrap();
        assert!(report.awb_statistics.is_none());
        read_cell_dn_as_mosaic(denoiser.current_cleaned_mosaic(), extent, vk::Offset2D { x: 0, y: 0 })
    };

    // 0. Эталон полного пропуска (HotPixels=Disabled, Temporal=Disabled, Spatial=Off).
    denoiser.set_active_layers(ActiveDenoiseLayers::ALL_OFF);
    let out_all_off = run_frame(&mut denoiser, 1, &raw_f1);

    // 1. Только HotPixels (Temporal=Disabled, Spatial=Off):
    //    горячий пиксель (20, 20) вылечен, временное сложение НЕ запускается и inline_hook НЕ вызывается.
    denoiser.set_active_layers(ActiveDenoiseLayers {
        hot_pixels: LayerState::Enabled,
        temporal: LayerState::Disabled,
        alignment: LayerState::Enabled,
        spatial: FusedSpatialMode::Off,
    });
    let out_hot_only = run_frame(&mut denoiser, 2, &raw_f1);
    assert_eq!(
        hook_calls.load(Ordering::Relaxed),
        0,
        "при Temporal=Off совмещение не должно вызываться"
    );
    assert!(
        matches!(denoiser.last_outcome(), FusedOutcome::Restarted { .. }),
        "без временного слоя кадр обязан быть одиночным Restart"
    );
    assert!(
        out_hot_only[hot_idx] < out_all_off[hot_idx] * 0.8,
        "горячий пиксель должен быть подавлен (было {}, стало {})",
        out_all_off[hot_idx],
        out_hot_only[hot_idx]
    );
    // Нормальные пиксели (вдали от hot_idx) совпадают с ALL_OFF.
    assert!(
        (out_hot_only[10 * width as usize + 10] - out_all_off[10 * width as usize + 10]).abs() < 1e-4,
        "без spatial/temporal нормальный пиксель не должен сдвигаться"
    );

    // 2. Только Spatial (HotPixels=Disabled, Temporal=Disabled, Spatial=Bilateral3x3):
    //    второй кадр не складывается с первым, но пространственный фильтр сглаживает шум.
    denoiser.set_active_layers(ActiveDenoiseLayers::ALL_OFF);
    let out_f2_off = run_frame(&mut denoiser, 3, &raw_f2);
    denoiser.set_active_layers(ActiveDenoiseLayers {
        hot_pixels: LayerState::Disabled,
        temporal: LayerState::Disabled,
        alignment: LayerState::Disabled,
        spatial: FusedSpatialMode::Bilateral3x3,
    });
    let out_spatial_only = run_frame(&mut denoiser, 4, &raw_f2);
    assert_eq!(hook_calls.load(Ordering::Relaxed), 0);
    assert!(matches!(denoiser.last_outcome(), FusedOutcome::Restarted { .. }));
    assert!(
        mean_abs_diff(&out_spatial_only, &out_f2_off) > 0.001,
        "spatial Bilateral3x3 должен изменять зашумлённый кадр"
    );

    // 3. Переключение Temporal: Disabled -> Enabled!
    //    Первый кадр после включения обязан пойти как чистый Restart (Reenabled), а следующий — Fold!
    denoiser.set_active_layers(ActiveDenoiseLayers {
        hot_pixels: LayerState::Enabled,
        temporal: LayerState::Enabled,
        alignment: LayerState::Enabled,
        spatial: FusedSpatialMode::Off,
    });
    let _out_t1 = run_frame(&mut denoiser, 5, &raw_f1);
    assert!(
        matches!(denoiser.last_outcome(), FusedOutcome::Restarted { .. }),
        "первый кадр после возврата Temporal обязан быть чистым рестартом"
    );
    assert_eq!(
        hook_calls.load(Ordering::Relaxed),
        1,
        "при Temporal=On совмещение включается"
    );

    let out_t2 = run_frame(&mut denoiser, 6, &raw_f2);
    assert!(
        matches!(denoiser.last_outcome(), FusedOutcome::Folded { .. }),
        "второй кадр при Temporal=On обязан сложиться с первым"
    );
    assert_eq!(hook_calls.load(Ordering::Relaxed), 2);
    // Сложенный кадр 2 ближе к кадру 1 (out_hot_only), чем несложенный кадр 2 (out_f2_off).
    assert!(
        mean_abs_diff(&out_t2, &out_hot_only) < mean_abs_diff(&out_f2_off, &out_hot_only),
        "временное сложение должно сближать кадр 2 со средним кадров"
    );
}
