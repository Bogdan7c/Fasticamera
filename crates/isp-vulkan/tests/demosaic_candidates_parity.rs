//! Паритет однопроходных кандидатов демозаика (`Bilinear`, `HamiltonAdams`, `HalfResGuided`) между
//! эталоном `isp-model::demosaic::candidates` и GPU-стендом V4 (`VideoHeadroomWorkload`), а также
//! проверка экономии памяти (`gpu_bytes`) и неизменности эталонного Menon 2007.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

#[path = "../../isp-model/tests/support/mod.rs"]
mod isp_support;
mod quality_support;

use ash::vk;
use camera_contract::capabilities::LensShading;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::frame_sink::{FrameSink, OffscreenFrameSink, OffscreenFrameSinkDesc};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::storage_image::StorageFormatPolicy;
use isp_model::cfa::BayerPattern;
use isp_model::color::dng::CameraNeutral;
use isp_model::demosaic::DemosaicMethod;
use isp_model::demosaic::candidates::{DemosaicCandidate, demosaic_candidate};
use isp_model::image::{DisplayGamut, LinearCameraRgb, RawMosaic};
use isp_model::levels::NormalizationLevels;
use isp_model::params::{FrameInputs, IspParams, ProcessingControls};
use isp_model::pipeline::run_reference;
use isp_model::sensor::SensorDescription;
use isp_model::test_patterns::{color_bars, mosaic_from_rgb, slanted_edge, zone_plate};
use isp_vulkan::quality::{
    DemosaicOutputCoupling, DemosaicVariant, HeadroomPass, HeadroomTuning, LevelsVariant, QualityOutputFormat,
    StreamGeneration, VideoFrameInput, VideoHeadroomConfig, VideoHeadroomWorkload,
};
use quality_support::{assert_no_validation_errors, gpu_context_or_skip, max_rgb_difference, read_rgb};

const PATTERNS: [(BayerPattern, &str); 4] = [
    (BayerPattern::RGGB, "rggb"),
    (BayerPattern::GRBG, "grbg"),
    (BayerPattern::GBRG, "gbrg"),
    (BayerPattern::BGGR, "bggr"),
];

const CANDIDATES: [(DemosaicCandidate, DemosaicVariant, &str); 3] = [
    (DemosaicCandidate::Bilinear, DemosaicVariant::Bilinear, "bilinear"),
    (
        DemosaicCandidate::HamiltonAdams,
        DemosaicVariant::HamiltonAdams,
        "hamilton_adams",
    ),
    (
        DemosaicCandidate::HalfResGuided,
        DemosaicVariant::HalfResGuided,
        "half_res_guided",
    ),
];

fn synthetic_raw_from_scene(
    scene: &LinearCameraRgb,
    pattern: BayerPattern,
    color_profile: isp_model::color::dng::DngColorProfile,
) -> (RawMosaic, IspParams) {
    let wb_mosaic = mosaic_from_rgb(scene, pattern).unwrap();
    let samples: Vec<u16> = wb_mosaic
        .samples()
        .iter()
        .map(|&v| (v.clamp(0.0, 1.0) * 1023.0).round() as u16)
        .collect();
    let size = wb_mosaic.size();
    let raw = RawMosaic::new(size, pattern, samples).unwrap();
    let levels = NormalizationLevels::new([0.0; 4], 1023.0).unwrap();
    let sensor = SensorDescription::new(pattern, levels, color_profile, LensShading::AppliedByVendor);
    let neutral = CameraNeutral::new([1.0, 1.0, 1.0]).unwrap();
    let controls =
        ProcessingControls::with_defaults(neutral, DemosaicMethod::Quality, DisplayGamut::Srgb).with_legacy_tone();
    let frame = FrameInputs {
        levels: sensor.static_levels(),
    };
    let params = IspParams::resolve(&sensor, &frame, &controls).unwrap();
    (raw, params)
}

#[test]
fn single_pass_demosaic_candidates_match_cpu_reference_across_patterns_and_scenes() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let base_capture =
        isp_support::real_capture::load_real_capture(&isp_support::assets_dir(), "real-main-lamp-gray-tile");
    let color_profile = *base_capture.sensor.color_profile();

    let size = PixelSize::new(64, 48);
    let scenes: [(&str, LinearCameraRgb); 3] = [
        ("zone_plate", zone_plate(size, 0.42).unwrap()),
        ("slanted_edge", slanted_edge(size, 18.0, 0.1, 0.9).unwrap()),
        ("color_bars", color_bars(size, 0.9).unwrap()),
    ];

    let extent = vk::Extent2D {
        width: size.width,
        height: size.height,
    };

    for &(cpu_cand, gpu_var, cand_name) in &CANDIDATES {
        let config = VideoHeadroomConfig {
            frame_slots: 1,
            output_format: QualityOutputFormat::PreferTenBitUnorm,
            tuning: HeadroomTuning {
                demosaic: gpu_var,
                ..HeadroomTuning::PRODUCT
            },
            ..VideoHeadroomConfig::default()
        };
        let mut workload = VideoHeadroomWorkload::new(&context, extent, &config).unwrap();
        let mut sink = OffscreenFrameSink::new(
            &context,
            &OffscreenFrameSinkDesc {
                extent,
                format_policy: StorageFormatPolicy::PreferTenBitUnorm,
                frame_slots: 1,
                reader: ConsumerStage::Fragment,
            },
        )
        .unwrap();

        for (scene_name, scene) in &scenes {
            for (pattern, pat_name) in PATTERNS {
                let (raw, params) = synthetic_raw_from_scene(scene, pattern, color_profile);
                let cpu_wb = run_reference(&raw, &params).unwrap().white_balanced;
                let cpu_rgb = demosaic_candidate(&cpu_wb, cpu_cand);

                let synth = SyntheticRaw16::new(&context, size.width, size.height, raw.samples()).unwrap();
                let source = synth.source();
                let input = VideoFrameInput {
                    source: &source,
                    params: &params,
                    valid_area: ValidArea {
                        left: 0,
                        top: 0,
                        width: size.width,
                        height: size.height,
                    },
                    stream: StreamGeneration(1),
                    sequence: 0,
                    presentation_time_ns: 0,
                };
                run_one_shot_blocking(&context, |cb| {
                    source.record_acquire_for(&context, cb, ConsumerStage::Compute);
                    let outcome = workload.record(cb, 0, &input, &mut sink).unwrap();
                    assert!(matches!(
                        outcome,
                        isp_vulkan::quality::HeadroomRecordOutcome::Recorded { .. }
                    ));
                    source.record_release_for(&context, cb, ConsumerStage::Compute);
                    Ok(())
                })
                .unwrap();
                sink.after_submit(0).unwrap();
                let _timings = workload.collect(0).unwrap();

                let gpu_rgb = read_rgb(workload.planes().linear_rgb().unwrap());
                for (i, px) in gpu_rgb.iter().enumerate() {
                    assert!(
                        px.iter().all(|c| c.is_finite()),
                        "{cand_name}/{scene_name}/{pat_name}: нечисловой пиксель #{i}: {px:?}"
                    );
                }
                let (diff, (dx, dy)) = max_rgb_difference(&gpu_rgb, cpu_rgb.pixels(), size.width);
                println!("{cand_name}/{scene_name}/{pat_name}: max |Δ| = {diff:e} в ({dx}, {dy})");
                assert!(
                    diff < 1e-5,
                    "{cand_name}/{scene_name}/{pat_name}: расхождение GPU vs CPU {diff:e} в ({dx}, {dy})"
                );
            }
        }
    }

    assert_no_validation_errors(&context);
    assert_eq!(
        context.live_objects(),
        baseline,
        "утечек объектов Vulkan быть не должно"
    );
}

#[test]
fn planes_memory_footprint_shrinks_for_separate_and_fused_single_pass_variants() {
    let Some(context) = gpu_context_or_skip() else { return };
    let extent = vk::Extent2D { width: 128, height: 96 };
    let single_plane = u64::from(extent.width) * u64::from(extent.height) * 4;

    let menon = VideoHeadroomWorkload::new(&context, extent, &VideoHeadroomConfig::default()).unwrap();
    let sep_ha = VideoHeadroomWorkload::new(
        &context,
        extent,
        &VideoHeadroomConfig {
            tuning: HeadroomTuning {
                demosaic: DemosaicVariant::HamiltonAdams,
                coupling: DemosaicOutputCoupling::SeparatePlanes,
                ..HeadroomTuning::PRODUCT
            },
            ..VideoHeadroomConfig::default()
        },
    )
    .unwrap();
    let fused_ha = VideoHeadroomWorkload::new(
        &context,
        extent,
        &VideoHeadroomConfig {
            tuning: HeadroomTuning {
                demosaic: DemosaicVariant::HamiltonAdams,
                levels: LevelsVariant::Cell2x2,
                coupling: DemosaicOutputCoupling::FusedDirect,
                ..HeadroomTuning::PRODUCT
            },
            ..VideoHeadroomConfig::default()
        },
    )
    .unwrap();

    assert_eq!(menon.planes().gpu_bytes(), single_plane * 7);
    assert_eq!(sep_ha.planes().gpu_bytes(), single_plane * 4);
    assert_eq!(fused_ha.planes().gpu_bytes(), single_plane);
    assert_no_validation_errors(&context);
}

#[test]
fn reference_menon_is_unaffected_and_cell2x2_levels_executes_cleanly() {
    let Some(context) = gpu_context_or_skip() else { return };
    let base_capture =
        isp_support::real_capture::load_real_capture(&isp_support::assets_dir(), "real-main-lamp-gray-tile");
    let size = PixelSize::new(64, 48);
    let scene = zone_plate(size, 0.42).unwrap();
    let (raw, params) = synthetic_raw_from_scene(&scene, BayerPattern::BGGR, *base_capture.sensor.color_profile());
    let cpu_menon = run_reference(&raw, &params).unwrap();
    let extent = vk::Extent2D {
        width: size.width,
        height: size.height,
    };

    let run_mode = |levels: LevelsVariant, demosaic: DemosaicVariant| -> (Vec<[f32; 3]>, Vec<HeadroomPass>) {
        let cfg = VideoHeadroomConfig {
            frame_slots: 1,
            output_format: QualityOutputFormat::PreferTenBitUnorm,
            tuning: HeadroomTuning {
                demosaic,
                levels,
                ..HeadroomTuning::PRODUCT
            },
            ..VideoHeadroomConfig::default()
        };
        let mut workload = VideoHeadroomWorkload::new(&context, extent, &cfg).unwrap();
        let mut sink = OffscreenFrameSink::new(
            &context,
            &OffscreenFrameSinkDesc {
                extent,
                format_policy: StorageFormatPolicy::PreferTenBitUnorm,
                frame_slots: 1,
                reader: ConsumerStage::Fragment,
            },
        )
        .unwrap();
        let synth = SyntheticRaw16::new(&context, size.width, size.height, raw.samples()).unwrap();
        let source = synth.source();
        let input = VideoFrameInput {
            source: &source,
            params: &params,
            valid_area: ValidArea {
                left: 0,
                top: 0,
                width: size.width,
                height: size.height,
            },
            stream: StreamGeneration(1),
            sequence: 0,
            presentation_time_ns: 0,
        };
        run_one_shot_blocking(&context, |cb| {
            source.record_acquire_for(&context, cb, ConsumerStage::Compute);
            workload.record(cb, 0, &input, &mut sink).unwrap();
            source.record_release_for(&context, cb, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        sink.after_submit(0).unwrap();
        let collect = workload.collect(0).unwrap();
        let passes = match collect {
            isp_vulkan::quality::HeadroomTimingCollect::Ready(t) => t.passes.into_iter().map(|p| p.pass).collect(),
            _ => Vec::new(),
        };
        (read_rgb(workload.planes().linear_rgb().unwrap()), passes)
    };

    let (menon_rgb, menon_passes) = run_mode(LevelsVariant::PerSample, DemosaicVariant::Reference);
    let (diff, at) = max_rgb_difference(&menon_rgb, cpu_menon.camera_rgb.pixels(), size.width);
    assert_eq!(diff, 0.0, "Menon должен оставаться бит-в-бит: {diff:e} в {at:?}");
    assert!(menon_passes.is_empty() || menon_passes.contains(&HeadroomPass::Output));

    let (cell_rgb, _) = run_mode(LevelsVariant::Cell2x2, DemosaicVariant::HamiltonAdams);
    assert!(cell_rgb.iter().flatten().all(|c| c.is_finite()));
    assert_no_validation_errors(&context);
}
