//! Тесты GPU 3D-LUT с логарифмическим шейпером (`LogShaperLut`), слитых проходов `FusedDirect`
//! и проверки отклонённых несовместимых конфигураций в `VideoHeadroomConfig::validate`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod saturation_support;

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::frame_sink::{FrameSink, OffscreenFrameSink, OffscreenFrameSinkDesc};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::storage_image::StorageFormatPolicy;
use isp_model::color_lut_probe::{ColorLutEvaluator, ColorLutScheme, LogShaper};
use isp_model::demosaic::candidates::{DemosaicCandidate, demosaic_candidate};
use isp_model::image::DisplayGamut;
use isp_model::lens_shading::LensShadingStep;
use isp_model::params::{IspParams, ProcessingControls};
use isp_model::pipeline::run_reference;
use isp_model::white_level::WhiteLevelField;
use isp_vulkan::quality::{
    DemosaicOutputCoupling, DemosaicProbe, DemosaicVariant, HeadroomPass, HeadroomTimingCollect, HeadroomTuning,
    LevelsVariant, LutGridSize, LutWhiteScheme, OutputColorTail, OutputStageSkips, OutputToneModel, QualityError,
    QualityOutputFormat, StabilizerMock, StreamGeneration, VideoFrameInput, VideoHeadroomConfig, VideoHeadroomWorkload,
};
use isp_vulkan::saturation::{SceneContent, synthesize_raw10};
use lens_shading_support::asymmetric_map;
use saturation_support::quality_params;
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip};

const WIDTH: u32 = 128;
const HEIGHT: u32 = 96;

fn render_with_params(
    context: &GpuContext,
    tuning: HeadroomTuning,
    params: &IspParams,
    raw: &SyntheticRaw10,
) -> (Vec<[f32; 4]>, Vec<HeadroomPass>, u64) {
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let config = VideoHeadroomConfig {
        frame_slots: 1,
        output_format: QualityOutputFormat::PreferTenBitUnorm,
        tuning,
        ..VideoHeadroomConfig::default()
    };
    let mut workload = VideoHeadroomWorkload::new(context, extent, &config).unwrap();
    let mut sink = OffscreenFrameSink::new(
        context,
        &OffscreenFrameSinkDesc {
            extent,
            format_policy: StorageFormatPolicy::PreferTenBitUnorm,
            frame_slots: 1,
            reader: ConsumerStage::Fragment,
        },
    )
    .unwrap();
    let source = raw.source();
    let input = VideoFrameInput {
        source: &source,
        params,
        valid_area: ValidArea {
            left: 0,
            top: 0,
            width: WIDTH,
            height: HEIGHT,
        },
        stream: StreamGeneration(1),
        sequence: 0,
        presentation_time_ns: 0,
    };
    run_one_shot_blocking(context, |cb| {
        source.record_acquire_for(context, cb, ConsumerStage::Compute);
        workload.record(cb, 0, &input, &mut sink).unwrap();
        source.record_release_for(context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    sink.after_submit(0).unwrap();
    let passes = match workload.collect(0).unwrap() {
        HeadroomTimingCollect::Ready(t) => t.passes.into_iter().map(|p| p.pass).collect(),
        _ => Vec::new(),
    };
    let pixels = read_storage_image_rgba(sink.image(0).unwrap(), sink.last_use(0).unwrap()).unwrap();
    (pixels, passes, workload.lut_gpu_bytes())
}

fn max_and_mean_code_diff(a: &[[f32; 4]], b: &[[f32; 4]]) -> (f32, f32) {
    let mut max_codes = 0.0_f32;
    let mut sum_codes = 0.0_f64;
    let mut count = 0usize;
    for (pa, pb) in a.iter().zip(b.iter()) {
        for c in 0..3 {
            let d = (pa[c] - pb[c]).abs() * 1023.0;
            max_codes = max_codes.max(d);
            sum_codes += f64::from(d);
            count += 1;
        }
    }
    (max_codes, (sum_codes / count as f64) as f32)
}

#[test]
fn fused_exact_matches_separate_exact_within_one_10bit_code() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let params = quality_params(DisplayGamut::Srgb);
    let frame = synthesize_raw10(PixelSize::new(WIDTH, HEIGHT), SceneContent::default(), 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();

    for demosaic in [
        DemosaicVariant::Bilinear,
        DemosaicVariant::HamiltonAdams,
        DemosaicVariant::HalfResGuided,
    ] {
        let sep_tuning = HeadroomTuning {
            demosaic,
            coupling: DemosaicOutputCoupling::SeparatePlanes,
            ..HeadroomTuning::PRODUCT
        };
        let fused_tuning = HeadroomTuning {
            demosaic,
            coupling: DemosaicOutputCoupling::FusedDirect,
            output_tone_model: OutputToneModel::AgxOnly,
            ..HeadroomTuning::PRODUCT
        };
        let (sep_px, _, _) = render_with_params(&context, sep_tuning, &params, &raw);
        let (fused_px, passes, lut_bytes) = render_with_params(&context, fused_tuning, &params, &raw);
        assert_eq!(lut_bytes, 0);
        if !passes.is_empty() {
            assert!(passes.contains(&HeadroomPass::FusedDemosaicOutput));
            assert!(!passes.contains(&HeadroomPass::Output));
        }

        let (max_codes, mean_codes) = max_and_mean_code_diff(&sep_px, &fused_px);
        let max_val = fused_px
            .iter()
            .flat_map(|p| p[..3].iter().copied())
            .fold(0.0_f32, f32::max);
        let min_val = fused_px
            .iter()
            .flat_map(|p| p[..3].iter().copied())
            .fold(1.0_f32, f32::min);
        assert!(max_val - min_val > 0.1, "{demosaic:?}: выход слишком плоский");
        println!("FusedExact {demosaic:?}: max Δ={max_codes:.3} codes, mean Δ={mean_codes:.4} codes");
        assert!(
            max_codes <= 1.01,
            "{demosaic:?}: расхождение Fused vs Separate = {max_codes} кодов"
        );
    }

    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn log_shaper_lut_bake_cache_and_dual_white_accuracy() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();

    let mut params = quality_params(DisplayGamut::Srgb);
    let shading_map = asymmetric_map(12, 9);
    params.lens_shading = LensShadingStep::Apply(shading_map);

    let frame = synthesize_raw10(PixelSize::new(WIDTH, HEIGHT), SceneContent::default(), 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();

    let exact_tuning = HeadroomTuning {
        demosaic: DemosaicVariant::HamiltonAdams,
        coupling: DemosaicOutputCoupling::FusedDirect,
        ..HeadroomTuning::PRODUCT
    };
    let (exact_px, _, _) = render_with_params(&context, exact_tuning, &params, &raw);

    // 1. Точность SingleCenter и DualCenterCorner против Exact.
    for (size, white_scheme) in [
        (LutGridSize::Grid33, LutWhiteScheme::SingleCenter),
        (LutGridSize::Grid65, LutWhiteScheme::SingleCenter),
        (LutGridSize::Grid33, LutWhiteScheme::DualCenterCorner),
        (LutGridSize::Grid65, LutWhiteScheme::DualCenterCorner),
    ] {
        let tuning = HeadroomTuning {
            demosaic: DemosaicVariant::HamiltonAdams,
            color_tail: OutputColorTail::LogShaperLut { size, white_scheme },
            coupling: DemosaicOutputCoupling::FusedDirect,
            ..HeadroomTuning::PRODUCT
        };
        let (lut_px, _, lut_bytes) = render_with_params(&context, tuning, &params, &raw);
        let expected_bytes = u64::from(size.size()).pow(3)
            * 8
            * if matches!(white_scheme, LutWhiteScheme::DualCenterCorner) {
                2
            } else {
                1
            };
        assert_eq!(lut_bytes, expected_bytes);

        let (max_codes, mean_codes) = max_and_mean_code_diff(&lut_px, &exact_px);
        println!("GPU LUT {size:?}/{white_scheme:?} vs Exact: max={max_codes:.2}, mean={mean_codes:.3} codes");
        assert!(
            mean_codes < 8.0,
            "{size:?}/{white_scheme:?}: слишком большая средняя ошибка {mean_codes}"
        );
    }

    // 2. Прямая сверка GPU LUT (65^3 Single) против CPU ColorLutEvaluator на реальном кадре.
    let mut flat_params = quality_params(DisplayGamut::Srgb);
    flat_params.lens_shading = LensShadingStep::Skip(isp_model::lens_shading::LensShadingSkipReason::NotCalibrated);
    let tuning_single65 = HeadroomTuning {
        demosaic: DemosaicVariant::HalfResGuided,
        color_tail: OutputColorTail::LogShaperLut {
            size: LutGridSize::Grid65,
            white_scheme: LutWhiteScheme::SingleCenter,
        },
        coupling: DemosaicOutputCoupling::SeparatePlanes,
        ..HeadroomTuning::PRODUCT
    };
    let (gpu_sep_lut, _, _) = render_with_params(&context, tuning_single65, &flat_params, &raw);
    let legacy = IspParams {
        tone_base: isp_model::tone::base::ResolvedToneBase::Legacy,
        ..flat_params.clone()
    };
    let raw_cpu = isp_model::image::RawMosaic::new(
        PixelSize::new(frame.width, frame.height),
        flat_params.pattern,
        frame
            .bytes
            .chunks_exact(5)
            .flat_map(|g| {
                let b4 = g[4] as u16;
                [
                    ((g[0] as u16) << 2) | (b4 & 3),
                    ((g[1] as u16) << 2) | ((b4 >> 2) & 3),
                    ((g[2] as u16) << 2) | ((b4 >> 4) & 3),
                    ((g[3] as u16) << 2) | ((b4 >> 6) & 3),
                ]
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let wb = run_reference(&raw_cpu, &legacy).unwrap().white_balanced;
    let cam_rgb = demosaic_candidate(&wb, DemosaicCandidate::HalfResGuided);
    let field = WhiteLevelField::new(
        &flat_params.lens_shading,
        &flat_params.white_balance,
        isp_model::lens_shading::CropInValidArea::whole(PixelSize::new(WIDTH, HEIGHT)),
        isp_model::lens_shading::LensShadingSampling::PerSample,
    );
    let center_l = field.level_at(WIDTH / 2, HEIGHT / 2).max(1.0);
    let cpu_eval = ColorLutEvaluator::build(
        &flat_params,
        65,
        LogShaper::default_10bit(),
        ColorLutScheme::SingleWhiteLevel { white_level: center_l },
    )
    .unwrap();
    let cpu_px: Vec<[f32; 4]> = cam_rgb
        .pixels()
        .iter()
        .enumerate()
        .map(|(i, &rgb)| {
            let x = (i as u32) % WIDTH;
            let y = (i as u32) / WIDTH;
            let e = cpu_eval.evaluate_camera_rgb(&flat_params, rgb, field.level_at(x, y));
            [e[0], e[1], e[2], 1.0]
        })
        .collect();
    let (gpu_vs_cpu_max, gpu_vs_cpu_mean) = max_and_mean_code_diff(&gpu_sep_lut, &cpu_px);
    println!("GPU 65^3 LUT vs CPU ColorLutEvaluator: max={gpu_vs_cpu_max:.2}, mean={gpu_vs_cpu_mean:.3} codes");
    assert!(
        gpu_vs_cpu_mean < 1.5,
        "расхождение GPU vs CPU LUT: mean={gpu_vs_cpu_mean}"
    );

    // 3. Проверка грязного флага кэша 3D-LUT: 1-й кадр печёт, 2-й пропускает выпечку, 3-й после смены стиля печёт снова.
    let extent = vk::Extent2D {
        width: WIDTH,
        height: HEIGHT,
    };
    let cfg = VideoHeadroomConfig {
        frame_slots: 1,
        output_format: QualityOutputFormat::PreferTenBitUnorm,
        tuning: HeadroomTuning {
            demosaic: DemosaicVariant::HamiltonAdams,
            levels: LevelsVariant::Cell2x2,
            color_tail: OutputColorTail::LogShaperLut {
                size: LutGridSize::Grid33,
                white_scheme: LutWhiteScheme::DualCenterCorner,
            },
            coupling: DemosaicOutputCoupling::FusedDirect,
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
    let source = raw.source();
    let mut record_once = |seq: u64, frame_params: &IspParams| -> (Vec<[f32; 4]>, Vec<HeadroomPass>) {
        let input = VideoFrameInput {
            source: &source,
            params: frame_params,
            valid_area: ValidArea {
                left: 0,
                top: 0,
                width: WIDTH,
                height: HEIGHT,
            },
            stream: StreamGeneration(1),
            sequence: seq,
            presentation_time_ns: seq * 16_666_666,
        };
        run_one_shot_blocking(&context, |cb| {
            source.record_acquire_for(&context, cb, ConsumerStage::Compute);
            workload.record(cb, 0, &input, &mut sink).unwrap();
            source.record_release_for(&context, cb, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        sink.after_submit(0).unwrap();
        let passes = match workload.collect(0).unwrap() {
            HeadroomTimingCollect::Ready(t) => t.passes.into_iter().map(|p| p.pass).collect(),
            _ => Vec::new(),
        };
        let px = read_storage_image_rgba(sink.image(0).unwrap(), sink.last_use(0).unwrap()).unwrap();
        (px, passes)
    };

    let (px0, passes0) = record_once(0, &params);
    let (px1, passes1) = record_once(1, &params);
    let changed_neutral = isp_model::color::dng::CameraNeutral::new([0.85, 1.0, 0.72]).unwrap();
    let changed_controls = ProcessingControls::with_defaults(
        changed_neutral,
        isp_model::demosaic::DemosaicMethod::Quality,
        DisplayGamut::Srgb,
    );
    let capture = saturation_support::viewfinder_support::isp_support::real_capture::load_real_capture(
        &saturation_support::viewfinder_support::isp_support::assets_dir(),
        "real-main-lamp-gray-tile",
    );
    let changed_resolved = IspParams::resolve(
        &capture.sensor,
        &isp_model::params::FrameInputs {
            levels: capture.sensor.static_levels(),
        },
        &changed_controls,
    )
    .unwrap();
    let (px2, passes2) = record_once(2, &changed_resolved);

    assert_eq!(px0, px1, "повторный кадр того же стиля обязан совпадать бит в бит");
    assert_ne!(
        px0, px2,
        "смена экспозиции/тона обязана перепечь LUT и изменить пиксели"
    );
    if !passes0.is_empty() {
        assert!(passes0.contains(&HeadroomPass::LutBake));
        assert!(!passes1.contains(&HeadroomPass::LutBake));
        assert!(passes2.contains(&HeadroomPass::LutBake));
    }

    drop(workload);
    drop(sink);
    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn disallowed_fast_video_combinations_are_rejected_honestly() {
    let base = VideoHeadroomConfig::default();
    let bad_configs = [
        VideoHeadroomConfig {
            tuning: HeadroomTuning {
                demosaic: DemosaicVariant::Reference,
                coupling: DemosaicOutputCoupling::FusedDirect,
                ..HeadroomTuning::PRODUCT
            },
            ..base
        },
        VideoHeadroomConfig {
            tuning: HeadroomTuning {
                demosaic: DemosaicVariant::Probe(DemosaicProbe::Empty),
                coupling: DemosaicOutputCoupling::FusedDirect,
                ..HeadroomTuning::PRODUCT
            },
            ..base
        },
        VideoHeadroomConfig {
            tuning: HeadroomTuning {
                demosaic: DemosaicVariant::HamiltonAdams,
                coupling: DemosaicOutputCoupling::FusedDirect,
                stabilizer_mock: StabilizerMock::MergedWithOutput,
                ..HeadroomTuning::PRODUCT
            },
            ..base
        },
        VideoHeadroomConfig {
            output_format: QualityOutputFormat::HalfFloat,
            tuning: HeadroomTuning {
                demosaic: DemosaicVariant::HamiltonAdams,
                color_tail: OutputColorTail::LogShaperLut {
                    size: LutGridSize::Grid33,
                    white_scheme: LutWhiteScheme::SingleCenter,
                },
                ..HeadroomTuning::PRODUCT
            },
            ..base
        },
        VideoHeadroomConfig {
            tuning: HeadroomTuning {
                color_tail: OutputColorTail::LogShaperLut {
                    size: LutGridSize::Grid33,
                    white_scheme: LutWhiteScheme::SingleCenter,
                },
                output_skips: OutputStageSkips {
                    tone_base: true,
                    ..OutputStageSkips::NONE
                },
                ..HeadroomTuning::PRODUCT
            },
            ..base
        },
        VideoHeadroomConfig {
            tuning: HeadroomTuning {
                color_tail: OutputColorTail::LogShaperLut {
                    size: LutGridSize::Grid33,
                    white_scheme: LutWhiteScheme::SingleCenter,
                },
                stabilizer_mock: StabilizerMock::MergedWithOutput,
                ..HeadroomTuning::PRODUCT
            },
            ..base
        },
    ];
    for cfg in bad_configs {
        assert!(
            matches!(cfg.validate(), Err(QualityError::InvalidConfig { .. })),
            "конфиг {cfg:?} должен быть отклонён как InvalidConfig"
        );
    }

    // Проверка поддержки всех 4 основ тона (включая Legacy) и точности на сцене-пробнике `Probe` с реальным виньетированием.
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let probe_frame = synthesize_raw10(PixelSize::new(WIDTH, HEIGHT), SceneContent::Probe, 0).unwrap();
    let probe_raw = SyntheticRaw10::new(
        &context,
        probe_frame.width,
        probe_frame.height,
        probe_frame.row_stride_bytes,
        &probe_frame.bytes,
    )
    .unwrap();
    let shading_map = asymmetric_map(12, 9);

    for (name, tone_base, max_limit, mean_limit) in [
        ("AgX", isp_model::tone::base::ToneBase::default(), 60.0_f32, 2.0_f32),
        (
            "ACES",
            isp_model::tone::base::ToneBase::Aces(Default::default()),
            20.0_f32,
            2.0_f32,
        ),
        (
            "filmic",
            isp_model::tone::base::ToneBase::Filmic(Default::default()),
            38.0_f32,
            2.0_f32,
        ),
        ("Legacy", isp_model::tone::base::ToneBase::Legacy, 20.0_f32, 2.0_f32),
    ] {
        let mut p = quality_params(DisplayGamut::Srgb);
        p.tone_base = tone_base
            .resolve(isp_model::exposure::ExposureGain::UNITY, DisplayGamut::Srgb)
            .unwrap();
        p.lens_shading = LensShadingStep::Apply(shading_map.clone());
        let exact_tuning = HeadroomTuning {
            demosaic: DemosaicVariant::HamiltonAdams,
            coupling: DemosaicOutputCoupling::FusedDirect,
            ..HeadroomTuning::PRODUCT
        };
        let lut_tuning = HeadroomTuning {
            demosaic: DemosaicVariant::HamiltonAdams,
            color_tail: OutputColorTail::LogShaperLut {
                size: LutGridSize::Grid65,
                white_scheme: LutWhiteScheme::DualCenterCorner,
            },
            coupling: DemosaicOutputCoupling::FusedDirect,
            ..HeadroomTuning::PRODUCT
        };
        let (exact_px, _, _) = render_with_params(&context, exact_tuning, &p, &probe_raw);
        let (lut_px, _, _) = render_with_params(&context, lut_tuning, &p, &probe_raw);
        let (max_codes, mean_codes) = max_and_mean_code_diff(&lut_px, &exact_px);
        let ge2 = exact_px
            .iter()
            .zip(lut_px.iter())
            .filter(|(a, b)| (0..3).any(|c| ((a[c] - b[c]).abs() * 1023.0) >= 2.0))
            .count();
        println!(
            "GPU Probe {name} 65^3 Dual vs Exact: max={max_codes:.2}, mean={mean_codes:.3}, ge2={ge2}/{}",
            exact_px.len(),
        );
        assert!(
            max_codes <= max_limit,
            "{name}: пик ошибки LUT на Probe = {max_codes:.2} > {max_limit}"
        );
        assert!(
            mean_codes <= mean_limit,
            "{name}: средняя ошибка LUT на Probe = {mean_codes:.3} > {mean_limit}"
        );
    }

    drop(probe_raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
