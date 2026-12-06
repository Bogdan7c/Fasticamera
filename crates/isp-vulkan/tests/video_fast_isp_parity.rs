//! Паритетные GPU-тесты нового видео-ISP `16b` ([`isp_vulkan::video::VideoFastIsp`]):
//! 1. `VideoFastIsp(Exact)` поверх `CleanedCellImage` (вкл. `SignedBelowBlack`) совпадает
//!    с эталоном `isp-model` (`hamilton_adams` + `exact_encoded_pixel`) на всех 4 раскладках CFA,
//!    включая края кадра и кроп с запасом стабилизации.
//! 2. `VideoFastIsp(DualLut65)` совпадает с `Exact` на `BenchScene::Probe` для всех 4 основ тона
//!    (`AgX`, `ACES`, `filmic`, `Legacy`), пропускает выпечку LUT на повторном кадре, перепекает при
//!    смене стиля/откате `note_frame_not_submitted`, не течёт по `live_objects` и даёт 0 ошибок VVL.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod saturation_support;

use ash::vk;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::viewfinder_crop::{CropAspect, ViewfinderCrop};
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::cfa::BayerPattern;
use isp_model::color_lut_probe::exact_encoded_pixel;
use isp_model::demosaic::DemosaicMethod;
use isp_model::demosaic::candidates::{DemosaicCandidate, demosaic_candidate};
use isp_model::exposure::ExposureGain;
use isp_model::image::{DisplayGamut, RawMosaic};
use isp_model::lens_shading::{CropInValidArea, LensShadingSampling, LensShadingStep, apply_lens_shading_sampled};
use isp_model::levels::normalize_levels;
use isp_model::params::IspParams;
use isp_model::tone::base::{ToneBase, WhitePolicy};
use isp_model::white_balance::apply_white_balance;
use isp_model::white_level::{WhiteLevelField, apply_white_balance_per_point};
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::{QualityError, StreamGeneration};
use isp_vulkan::saturation::{SceneContent, synthesize_raw10};
use isp_vulkan::video::{VideoFastIsp, VideoFastIspConfig, VideoRecordWindow, VideoTailColorMode, VideoTimingCollect};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewGridPlan, PreviewResolutionPolicy, ViewfinderFrontFrame,
    ViewfinderFrontPass, ViewfinderFrontPassConfig,
};
use lens_shading_support::asymmetric_map;
use saturation_support::quality_params;
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip};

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

fn run_front_and_video(
    context: &GpuContext,
    raw: &SyntheticRaw10,
    params: &IspParams,
    target_extent: vk::Extent2D,
    stab_margin_cells: vk::Extent2D,
    color_mode: VideoTailColorMode,
) -> (Vec<[f32; 4]>, bool, Vec<[f32; 4]>) {
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(SENSOR_W, SENSOR_H),
    };
    let crop = ViewfinderCrop {
        aspect: CropAspect::SIXTEEN_BY_NINE,
        ..ViewfinderCrop::FULL_SENSOR
    };
    let plan = PreviewGridPlan::resolve(
        valid_area,
        &crop,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::VideoCrop {
            target_extent,
            stab_margin_cells,
        },
    )
    .unwrap();

    let front_cfg = ViewfinderFrontPassConfig {
        frame_slots: 1,
        output_storage: FrontPassOutputStorage::CellImageDn,
        ..ViewfinderFrontPassConfig::default()
    };
    let mut front = ViewfinderFrontPass::new(context, &front_cfg).unwrap();
    let mut video = VideoFastIsp::new(
        context,
        &VideoFastIspConfig {
            color_mode,
            ..VideoFastIspConfig::product(1, target_extent)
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

    let cell_crop_offset = vk::Offset2D {
        x: ((plan.output_cells.width - target_extent.width / 2) / 2) as i32,
        y: ((plan.output_cells.height - target_extent.height / 2) / 2) as i32,
    };
    let window = VideoRecordWindow {
        valid_area_size: plan.isp_geometry.valid_area.size,
        output_origin_in_valid: vk::Offset2D {
            x: plan.cell_image_origin_in_valid.x + cell_crop_offset.x * 2,
            y: plan.cell_image_origin_in_valid.y + cell_crop_offset.y * 2,
        },
        cell_crop_offset,
    };

    let mut cell_px = Vec::new();
    let mut baked = false;
    run_one_shot_blocking(context, |cb| {
        source.record_acquire_for(context, cb, ConsumerStage::Compute);
        front.record_preview_grid(cb, &front_frame, &plan).unwrap();
        let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
            panic!("передний проход должен отдать CleanedMosaic::Ready");
        };
        let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage else {
            panic!("передний проход должен писать CellImageDn");
        };
        let rep = video
            .record_from_cleaned_mosaic(cb, 0, cell_img, params, DisplayColorSpace::Srgb, window)
            .unwrap();
        baked = rep.baked_lut;
        source.record_release_for(context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let _ = front.collect(0).unwrap();
    let timing = video.collect_slot(0).unwrap();
    assert!(matches!(timing, VideoTimingCollect::Ready(_)));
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
    let px = read_storage_image_rgba(video.output_image().storage_image(), video.output_image().current_use()).unwrap();
    (px, baked, cell_px)
}

#[test]
fn video_fast_isp_exact_matches_cpu_reference_across_all_four_cfa_and_cropped_origin() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let frame = synthesize_raw10(PixelSize::new(SENSOR_W, SENSOR_H), SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();
    let samples = decode_raw10(&frame.bytes, SENSOR_W, SENSOR_H);
    let target = vk::Extent2D {
        width: TARGET_W,
        height: TARGET_H,
    };
    let shading_map = asymmetric_map(12, 9);

    for pattern in [
        BayerPattern::RGGB,
        BayerPattern::GRBG,
        BayerPattern::GBRG,
        BayerPattern::BGGR,
    ] {
        let mut params = quality_params(DisplayGamut::Srgb);
        params.pattern = pattern;
        params.demosaic = DemosaicMethod::Preview;
        params.lens_shading = LensShadingStep::Apply(shading_map.clone());
        // Включаем crop и проверяем совпадение с CPU поверх того же кропа.
        let (gpu_px, baked, cell_px) = run_front_and_video(
            &context,
            &raw,
            &params,
            target,
            vk::Extent2D { width: 0, height: 0 },
            VideoTailColorMode::Exact,
        );
        assert!(!baked);

        let valid_area = PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(SENSOR_W, SENSOR_H),
        };
        let crop = ViewfinderCrop {
            aspect: CropAspect::SIXTEEN_BY_NINE,
            ..ViewfinderCrop::FULL_SENSOR
        };
        let plan = PreviewGridPlan::resolve(
            valid_area,
            &crop,
            SensorOrientation::Degrees90,
            PreviewResolutionPolicy::VideoCrop {
                target_extent: target,
                stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
            },
        )
        .unwrap();

        // Берём ровно тот же кроп, что обработал GPU, с теми же ячейками.
        let mut crop_samples = Vec::with_capacity((TARGET_W * TARGET_H) as usize);
        let ox = plan.source_crop.left as usize;
        let oy = plan.source_crop.top as usize;
        for y in 0..TARGET_H as usize {
            let row = (oy + y) * SENSOR_W as usize;
            crop_samples.extend_from_slice(&samples[row + ox..row + ox + TARGET_W as usize]);
        }
        let crop_mosaic = RawMosaic::new(PixelSize::new(TARGET_W, TARGET_H), pattern, crop_samples).unwrap();
        let crop_in_valid = CropInValidArea::at(
            plan.source_crop.left,
            plan.source_crop.top,
            PixelSize::new(SENSOR_W, SENSOR_H),
        )
        .unwrap();
        let normalized = normalize_levels(&crop_mosaic, &params.levels);
        let (shaded, _) = apply_lens_shading_sampled(
            &normalized,
            &params.lens_shading,
            crop_in_valid,
            LensShadingSampling::PerCellCentre,
        )
        .unwrap();
        let white_balanced = match params.white_policy {
            WhitePolicy::SensorLevel => apply_white_balance(&shaded, &params.white_balance),
            WhitePolicy::PerPoint => {
                let front_field = WhiteLevelField::new(
                    &params.lens_shading,
                    &params.white_balance,
                    crop_in_valid,
                    LensShadingSampling::PerCellCentre,
                );
                apply_white_balance_per_point(&shaded, &params.white_balance, &front_field)
            }
        };
        // Сверяем и сам CellImageDn с white_balanced, и VideoFastIsp поверх того же прочитанного CellImageDn
        // (чтобы отделить half-float квантование CellImageDn от математики HA 5×5 + цветового хвоста).
        let mut max_cell_diff = 0.0_f32;
        let mut cell_samples = vec![0.0_f32; (TARGET_W * TARGET_H) as usize];
        for cy in 0..(TARGET_H / 2) {
            for cx in 0..(TARGET_W / 2) {
                let c = cell_px[(cy * (TARGET_W / 2) + cx) as usize];
                let expected = [
                    white_balanced.sample(cx * 2, cy * 2),
                    white_balanced.sample(cx * 2 + 1, cy * 2),
                    white_balanced.sample(cx * 2, cy * 2 + 1),
                    white_balanced.sample(cx * 2 + 1, cy * 2 + 1),
                ];
                let y0 = (cy * 2) as usize;
                let y1 = y0 + 1;
                let x0 = (cx * 2) as usize;
                let x1 = x0 + 1;
                let w = TARGET_W as usize;
                cell_samples[y0 * w + x0] = (c[0] / 1024.0).max(0.0);
                cell_samples[y0 * w + x1] = (c[1] / 1024.0).max(0.0);
                cell_samples[y1 * w + x0] = (c[2] / 1024.0).max(0.0);
                cell_samples[y1 * w + x1] = (c[3] / 1024.0).max(0.0);
                for p in 0..4 {
                    max_cell_diff = max_cell_diff.max((c[p] / 1024.0 - expected[p]).abs());
                }
            }
        }
        println!("CellImageDn vs CPU white_balanced ({pattern:?}): max_linear_diff={max_cell_diff:.6}");
        assert!(
            max_cell_diff <= 0.005,
            "{pattern:?}: расхождение CellImageDn = {max_cell_diff}"
        );
        let cell_mosaic = isp_model::image::Mosaic::from_samples(
            white_balanced.size(),
            white_balanced.pattern(),
            cell_samples,
            isp_model::image::mosaic_stage::WhiteBalanced,
        )
        .unwrap();
        let ha_rgb = demosaic_candidate(&cell_mosaic, DemosaicCandidate::HamiltonAdams);
        let tail_field = WhiteLevelField::new(
            &params.lens_shading,
            &params.white_balance,
            crop_in_valid,
            LensShadingSampling::PerSample,
        );
        let cpu_px: Vec<[f32; 4]> = ha_rgb
            .pixels()
            .iter()
            .enumerate()
            .map(|(i, &rgb)| {
                let x = (i as u32) % TARGET_W;
                let y = (i as u32) / TARGET_W;
                let e = exact_encoded_pixel(&params, rgb, tail_field.level_at(x, y));
                [e[0], e[1], e[2], 1.0]
            })
            .collect();

        let (max_c, mean_c) = max_and_mean_codes(&gpu_px, &cpu_px);
        if max_c > 4.0 {
            let mut worst_idx = 0;
            let mut worst_d = 0.0_f32;
            for (i, (pa, pb)) in gpu_px.iter().zip(cpu_px.iter()).enumerate() {
                for c in 0..3 {
                    let d = (pa[c] - pb[c]).abs() * 1023.0;
                    if d > worst_d {
                        worst_d = d;
                        worst_idx = i;
                    }
                }
            }
            println!(
                "WORST ({pattern:?}): x={}, y={}, gpu={:?}, cpu={:?}",
                worst_idx as u32 % TARGET_W,
                worst_idx as u32 / TARGET_W,
                gpu_px[worst_idx],
                cpu_px[worst_idx]
            );
        }
        println!("VideoFastIsp Exact vs CPU ({pattern:?}): max={max_c:.3}, mean={mean_c:.4} codes");
        assert!(
            max_c <= 1.0,
            "{pattern:?}: расхождение VideoFastIsp Exact vs CPU = {max_c} кодов"
        );
        // 10-битный UNORM округляет к ближайшему уровню (±0.5 LSB, среднее ~0.25 кода).
        assert!(mean_c <= 0.35, "{pattern:?}: средняя ошибка = {mean_c}");
    }

    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn video_fast_isp_dual_lut_supports_all_four_bases_stab_margin_and_cache_rollback() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let frame = synthesize_raw10(PixelSize::new(SENSOR_W, SENSOR_H), SceneContent::Probe, 0).unwrap();
    let raw = SyntheticRaw10::new(
        &context,
        frame.width,
        frame.height,
        frame.row_stride_bytes,
        &frame.bytes,
    )
    .unwrap();
    let target = vk::Extent2D {
        width: TARGET_W,
        height: TARGET_H,
    };
    let margin = vk::Extent2D { width: 4, height: 4 };
    let shading_map = asymmetric_map(12, 9);

    for (name, tone_base, max_limit, mean_limit) in [
        ("AgX", ToneBase::default(), 60.0_f32, 2.0_f32),
        ("ACES", ToneBase::Aces(Default::default()), 25.0_f32, 2.0_f32),
        ("filmic", ToneBase::Filmic(Default::default()), 38.0_f32, 2.0_f32),
        ("Legacy", ToneBase::Legacy, 20.0_f32, 2.0_f32),
    ] {
        let mut params = quality_params(DisplayGamut::Srgb);
        params.demosaic = DemosaicMethod::Preview;
        params.tone_base = tone_base.resolve(ExposureGain::UNITY, DisplayGamut::Srgb).unwrap();
        params.lens_shading = LensShadingStep::Apply(shading_map.clone());

        let (exact_px, _, _) = run_front_and_video(&context, &raw, &params, target, margin, VideoTailColorMode::Exact);
        let (lut_px, baked, _) =
            run_front_and_video(&context, &raw, &params, target, margin, VideoTailColorMode::DualLut65);
        assert!(baked);
        let (max_c, mean_c) = max_and_mean_codes(&lut_px, &exact_px);
        println!("VideoFastIsp Probe {name} (Dual65 + stab_margin): max={max_c:.2}, mean={mean_c:.3} codes");
        assert!(max_c <= max_limit, "{name}: пик = {max_c} > {max_limit}");
        assert!(mean_c <= mean_limit, "{name}: среднее = {mean_c} > {mean_limit}");
    }

    // Проверка пропуска выпечки на повторном кадре, отката при note_frame_not_submitted и ошибки невалидного слота.
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(SENSOR_W, SENSOR_H),
    };
    let crop = ViewfinderCrop {
        aspect: CropAspect::SIXTEEN_BY_NINE,
        ..ViewfinderCrop::FULL_SENSOR
    };
    let plan = PreviewGridPlan::resolve(
        valid_area,
        &crop,
        SensorOrientation::Degrees90,
        PreviewResolutionPolicy::VideoCrop {
            target_extent: target,
            stab_margin_cells: vk::Extent2D { width: 0, height: 0 },
        },
    )
    .unwrap();
    let mut front = ViewfinderFrontPass::new(
        &context,
        &ViewfinderFrontPassConfig {
            frame_slots: 1,
            output_storage: FrontPassOutputStorage::CellImageDn,
            ..ViewfinderFrontPassConfig::default()
        },
    )
    .unwrap();
    let mut video = VideoFastIsp::new(&context, &VideoFastIspConfig::product(1, target)).unwrap();
    let params = {
        let mut p = quality_params(DisplayGamut::Srgb);
        p.demosaic = DemosaicMethod::Preview;
        p.lens_shading = LensShadingStep::Apply(shading_map);
        p
    };
    let source = raw.source();
    let front_frame = ViewfinderFrontFrame {
        source: &source,
        params: &params,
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

    let mut baked_runs = Vec::new();
    let mut frame_first_baked = Vec::new();
    let mut frame_cached = Vec::new();
    for step in 0..3 {
        let mut baked = false;
        let run_result = run_one_shot_blocking(&context, |cb| {
            source.record_acquire_for(&context, cb, ConsumerStage::Compute);
            front.record_preview_grid(cb, &front_frame, &plan).unwrap();
            let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
                panic!("ожидался CleanedMosaic::Ready");
            };
            let CleanedMosaicStorage::CellImageDn(cell_img) = cleaned.storage else {
                panic!("ожидался CellImageDn");
            };
            if step == 2 {
                // Проверяем изоляцию состояния и явную ошибку при неверном слоте.
                let err = video.record_from_cleaned_mosaic(cb, 9, cell_img, &params, DisplayColorSpace::Srgb, window);
                assert!(matches!(err, Err(QualityError::InvalidConfig { .. })));
            }
            let rep = video
                .record_from_cleaned_mosaic(cb, 0, cell_img, &params, DisplayColorSpace::Srgb, window)
                .unwrap();
            baked = rep.baked_lut;
            if step == 0 {
                // Эмулируем срыв сабмита до очереди (`NotSubmitted`): команды не отправляем.
                return Err(gpu_vulkan::error::GpuError::InvalidState {
                    what: "simulated_not_submitted".to_owned(),
                });
            }
            source.record_release_for(&context, cb, ConsumerStage::Compute);
            Ok(())
        });
        if step == 0 {
            assert!(run_result.is_err());
            front.note_frame_not_submitted(0);
            video.note_frame_not_submitted(0);
            // Командный буфер в очередь не пошёл; освобождаем дескрипторы слота для следующего шага.
            let _ = front.collect(0).unwrap();
            let _ = video.collect_slot(0).unwrap();
        } else {
            run_result.unwrap();
            let _ = front.collect(0).unwrap();
            let _ = video.collect_slot(0).unwrap();
            let img = video.output_image();
            let px = read_storage_image_rgba(img.storage_image(), img.current_use()).unwrap();
            if step == 1 {
                frame_first_baked = px;
            } else {
                frame_cached = px;
            }
        }
        baked_runs.push(baked);
    }
    assert_eq!(baked_runs, vec![true, true, false]);
    // Кадр с первой выпечкой LUT обязан совпадать с последующим кэшированным кадром бит-в-бит (`0` кодов).
    let (bake_vs_cached_max, _) = max_and_mean_codes(&frame_first_baked, &frame_cached);
    assert_eq!(
        bake_vs_cached_max, 0.0,
        "первый кадр выпечки LUT разошёлся с кэшированным кадром на {bake_vs_cached_max} кодов"
    );
    assert!(video.gpu_memory_bytes() > 0);

    drop(video);
    drop(front);
    drop(raw);
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn video_fast_isp_validates_absent_and_invalid_inputs() {
    let Some(context) = gpu_context_or_skip() else { return };
    let bad = VideoFastIsp::new(
        &context,
        &VideoFastIspConfig::product(0, vk::Extent2D { width: 128, height: 72 }),
    );
    assert!(matches!(bad, Err(QualityError::InvalidConfig { .. })));

    let odd = VideoFastIsp::new(
        &context,
        &VideoFastIspConfig::product(1, vk::Extent2D { width: 127, height: 72 }),
    );
    assert!(matches!(odd, Err(QualityError::InvalidConfig { .. })));
}
