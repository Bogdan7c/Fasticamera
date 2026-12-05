//! GPU-тесты разбега снимка (`FusedSpatialStage::RunupTemporalOnly` → `FullSpatial`), копирования
//! `cell_output` в `StorageImage` и обратного экспорта `CleanedRaw16Exporter` для Cleaned DNG (сессия 10, DN8/DN9).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use std::sync::Arc;

use ash::vk;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use denoise_model::anchored::AlignmentReference;
use denoise_model::clip::SaturationLevel;
use denoise_model::hot_pixels::HotPixelParams;
use denoise_model::params::{AccumulationLimit, AlignmentTolerance, HistorySampler};
use denoise_model::spatial::SpatialParams;
use denoise_model::{FusedSpatialMode, NoiseCheckParams, TemporalParams};
use denoise_vulkan::{
    CleanedRaw16Exporter, FusedDenoiser, FusedDenoiserConfig, FusedPipelineProfile, FusedRawConfig, FusedRawFrame,
    FusedSpatialStage, TemporalFrameFacts, cleaned_dng_level_scale,
};
use gpu_vulkan::device_buffer::DeviceBuffer;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking, run_one_shot_blocking_traced};
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::storage_image::{
    StorageFormatPolicy, StorageImage, StorageImageDesc, StorageImagePreviousUse, StorageImageUsage,
};
use isp_model::cfa::BayerPattern;
use isp_model::demosaic::DemosaicMethod;
use isp_model::lens_shading::{LensShadingGainMap, LensShadingStep};
use isp_model::statistics::{AwbStatisticsSettings, TileGrid};
use isp_vulkan::lens_shading_map::LensShadingMapLimits;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{FrontPassAwbMode, LargestMosaicConfig, OutputAllocation, ViewfinderGeometry};
use support::preview_raw::{read_cell_dn_as_mosaic, synthetic_raw_frame};
use support::{
    assert_no_validation_errors, exposure, gpu_context_or_skip, isp_params, noise_model, shift, stream, thresholds,
};

fn preview_isp_params(pattern: BayerPattern) -> isp_model::params::IspParams {
    let mut params = isp_params(pattern);
    params.demosaic = DemosaicMethod::Preview;
    params
}

fn make_denoiser(
    context: &gpu_vulkan::context::GpuContext,
    width: u32,
    height: u32,
    mode: FusedSpatialMode,
) -> FusedDenoiser {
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
        spatial_mode: mode,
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

fn temporal_facts(seq: u64, noise: denoise_model::NoiseThresholds) -> TemporalFrameFacts {
    TemporalFrameFacts {
        stream: stream(),
        sequence: FrameSequence(seq),
        exposure: exposure(100),
        alignment: shift(0.0, 0.0),
        alignment_reference: AlignmentReference::PreviousFrame,
        noise,
    }
}

fn read_u16_samples(bytes: &[u8]) -> Vec<u16> {
    bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

#[test]
fn runup_temporal_only_matches_full_spatial_bit_for_bit() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (width, height) = (64_u32, 48_u32);
    let extent = vk::Extent2D { width, height };
    let params = preview_isp_params(BayerPattern::BGGR);
    let noise = thresholds(noise_model());
    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(width, height),
    };
    let geometry = ViewfinderGeometry {
        valid_area,
        crop: valid_area,
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };

    for mode in [FusedSpatialMode::Bilateral5x5, FusedSpatialMode::ChromaOnlyHalfRes] {
        let mut full_ref = make_denoiser(&context, width, height, mode);
        let mut with_runup = make_denoiser(&context, width, height, mode);

        let frames: Vec<SyntheticRaw16> = (0..5_u64)
            .map(|i| {
                let (samples, _) = synthetic_raw_frame(width, height, &params, 100 + i * 7, 0.0);
                SyntheticRaw16::new(&context, width, height, &samples).unwrap()
            })
            .collect();

        // Эталон: все 5 кадров через FullSpatial.
        let mut ref_pixels = Vec::new();
        for (idx, frame) in frames.iter().enumerate() {
            let seq = (idx + 1) as u64;
            let slot = idx % 2;
            let facts = temporal_facts(seq, noise);
            full_ref.prepare_frame(&facts);
            let source = frame.source();
            run_one_shot_blocking(&context, |cb| {
                source.record_acquire_for(&context, cb, ConsumerStage::Compute);
                let mosaic = full_ref
                    .record_still_raw_step(
                        cb,
                        &FusedRawFrame {
                            source: &source,
                            params: &params,
                            geometry,
                            awb_mode: FrontPassAwbMode::Skip,
                            frame_slot: slot,
                            stream: StreamGeneration(1),
                            sequence: seq,
                        },
                        FusedSpatialStage::FullSpatial,
                        None,
                    )
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidArgument { what: e.to_string() })?;
                if idx == 4 {
                    assert!(matches!(mosaic, CleanedMosaic::Ready(_)));
                }
                source.record_release_for(&context, cb, ConsumerStage::Compute);
                Ok(())
            })
            .unwrap();
            let _ = full_ref.collect_raw_slot(slot).unwrap();
            if idx == 4 {
                ref_pixels =
                    read_cell_dn_as_mosaic(full_ref.current_cleaned_mosaic(), extent, vk::Offset2D { x: 0, y: 0 });
            }
        }

        // Вариант снимка: 4 кадра разбега RunupTemporalOnly, затем 5-й кадр FullSpatial.
        for (idx, frame) in frames.iter().enumerate() {
            let seq = (idx + 1) as u64;
            let slot = idx % 2;
            let stage = if idx < 4 {
                FusedSpatialStage::RunupTemporalOnly
            } else {
                FusedSpatialStage::FullSpatial
            };
            let facts = temporal_facts(seq, noise);
            with_runup.prepare_frame(&facts);
            let source = frame.source();
            run_one_shot_blocking(&context, |cb| {
                source.record_acquire_for(&context, cb, ConsumerStage::Compute);
                let mosaic = with_runup
                    .record_still_raw_step(
                        cb,
                        &FusedRawFrame {
                            source: &source,
                            params: &params,
                            geometry,
                            awb_mode: FrontPassAwbMode::Skip,
                            frame_slot: slot,
                            stream: StreamGeneration(2),
                            sequence: seq,
                        },
                        stage,
                        None,
                    )
                    .map_err(|e| gpu_vulkan::error::GpuError::InvalidArgument { what: e.to_string() })?;
                if idx < 4 {
                    assert!(
                        !matches!(mosaic, CleanedMosaic::Ready(_)),
                        "во время разбега cell_output не должен считаться готовым: {mosaic:?}"
                    );
                } else {
                    assert!(matches!(mosaic, CleanedMosaic::Ready(_)));
                }
                source.record_release_for(&context, cb, ConsumerStage::Compute);
                Ok(())
            })
            .unwrap();
            let _ = with_runup.collect_raw_slot(slot).unwrap();
        }

        let runup_pixels =
            read_cell_dn_as_mosaic(with_runup.current_cleaned_mosaic(), extent, vk::Offset2D { x: 0, y: 0 });
        assert_eq!(runup_pixels.len(), ref_pixels.len());
        for (i, (&got, &want)) in runup_pixels.iter().zip(&ref_pixels).enumerate() {
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "{mode:?}: расхождение на отсчёте #{i}: {got} vs {want}"
            );
        }

        // Проверяем record_copy_cell_output_to в целевую картинку CleanedPhotoMosaic.
        let dst = StorageImage::new(
            &context,
            &StorageImageDesc {
                extent: vk::Extent2D {
                    width: width / 2,
                    height: height / 2,
                },
                format_policy: StorageFormatPolicy::HalfFloatOnly,
                usage: StorageImageUsage::ComputeWriteSampledReadTransferDst,
            },
        )
        .unwrap();
        run_one_shot_blocking(&context, |cb| {
            with_runup
                .record_copy_cell_output_to(cb, &dst, StorageImagePreviousUse::NotUsedYet)
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidArgument { what: e.to_string() })
        })
        .unwrap();
        let src_texels = match with_runup.current_cleaned_mosaic() {
            CleanedMosaic::Ready(f) => match f.storage {
                CleanedMosaicStorage::CellImageDn(c) => {
                    read_storage_image_rgba(c.image(), StorageImagePreviousUse::TransferRead).unwrap()
                }
                _ => panic!("ожидалось CellImageDn"),
            },
            _ => panic!("ожидалась Ready"),
        };
        let dst_texels =
            read_storage_image_rgba(&dst, StorageImagePreviousUse::SampledRead(ConsumerStage::Compute)).unwrap();
        assert_eq!(dst_texels.len(), src_texels.len());
        for (i, (a, b)) in dst_texels.iter().zip(&src_texels).enumerate() {
            for c in 0..4 {
                assert_eq!(a[c].to_bits(), b[c].to_bits(), "copy texel {i}[{c}]");
            }
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn cleaned_dng_level_scale_buckets_preserve_16bit_headroom() {
    assert_eq!(cleaned_dng_level_scale(1023), 64);
    assert_eq!(cleaned_dng_level_scale(4095), 16);
    assert_eq!(cleaned_dng_level_scale(16_383), 4);
    assert_eq!(cleaned_dng_level_scale(65_535), 1);
}

#[test]
fn cleaned_raw16_exporter_restores_levels_across_non_unit_wb_and_lsc_and_preserves_clipped_highlights() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (width, height) = (32_u32, 24_u32);
    let mut params = preview_isp_params(BayerPattern::RGGB);
    // Асимметричная карта виньетирования (усиления 1.1..1.5), чтобы проверить снятие LSC при экспорте.
    let map = LensShadingGainMap::new(
        4,
        3,
        vec![
            [1.1, 1.05, 1.05, 1.2],
            [1.2, 1.1, 1.1, 1.3],
            [1.3, 1.15, 1.15, 1.35],
            [1.4, 1.2, 1.2, 1.4],
            [1.15, 1.08, 1.08, 1.25],
            [1.25, 1.12, 1.12, 1.32],
            [1.35, 1.18, 1.18, 1.38],
            [1.45, 1.22, 1.22, 1.45],
            [1.2, 1.1, 1.1, 1.3],
            [1.3, 1.15, 1.15, 1.35],
            [1.4, 1.2, 1.2, 1.4],
            [1.5, 1.25, 1.25, 1.5],
        ],
    )
    .unwrap();
    params.lens_shading = LensShadingStep::Apply(Arc::new(map));

    // Однородные области без шума для точной проверки формулы:
    // y < 4: ниже чёрного (10 < 64) -> зажим в black * 64 = 4096;
    // y in 4..16: нейтральная середина (400) -> возврат 400 * 64 = 25600 без сдвига каналов от WB/LSC;
    // y >= 16: яркий свет (940), где R*2.0 > 1.0 клиппируется в cell_output, но raw_fallback возвращает 940 * 64 = 60160.
    let mut samples = vec![400_u16; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let v = if y < 4 {
                10
            } else if y >= 16 {
                940
            } else {
                400
            };
            samples[(y * width + x) as usize] = v;
        }
    }
    let frame = SyntheticRaw16::new(&context, width, height, &samples).unwrap();
    let fb_bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let fallback_buf = DeviceBuffer::new(&context, fb_bytes.len() as u64).unwrap();
    fallback_buf.upload_blocking(&fb_bytes).unwrap();

    let noise = thresholds(noise_model());
    let mut denoiser = make_denoiser(&context, width, height, FusedSpatialMode::Bilateral5x5);
    let mut exporter = CleanedRaw16Exporter::new(&context, 2).unwrap();
    denoiser.prepare_frame(&temporal_facts(1, noise));

    let valid_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(width, height),
    };
    let geometry = ViewfinderGeometry {
        valid_area,
        crop: valid_area,
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    let scale = cleaned_dng_level_scale(1023);
    assert_eq!(scale, 64);

    let mut pending = None;
    let run = run_one_shot_blocking_traced(&context, |cb| {
        let source = frame.source();
        source.record_acquire_for(&context, cb, ConsumerStage::Compute);
        let _ = denoiser
            .record_still_raw_step(
                cb,
                &FusedRawFrame {
                    source: &source,
                    params: &params,
                    geometry,
                    awb_mode: FrontPassAwbMode::Skip,
                    frame_slot: 0,
                    stream: StreamGeneration(1),
                    sequence: 1,
                },
                FusedSpatialStage::FullSpatial,
                None,
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidArgument { what: e.to_string() })?;
        pending = Some(
            denoiser
                .record_export_cleaned_raw16(cb, 0, &mut exporter, scale, Some(fallback_buf.read_only_binding()))
                .map_err(|e| gpu_vulkan::error::GpuError::InvalidArgument { what: e.to_string() })?,
        );
        source.record_release_for(&context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();

    let mut p = pending.unwrap();
    p.note_submitted(&run.work);
    let _ = denoiser.collect_raw_slot(0).unwrap();
    let exported = exporter.complete_after_fence(p, &run.proof).unwrap();
    let exported_u16 = read_u16_samples(exported.bytes());
    assert_eq!(exported_u16.len(), samples.len());

    // Тёмная зона (< чёрного): все каналы зажаты в 64 * 64 = 4096.
    for (x, &sample) in exported_u16.iter().take(width as usize).enumerate() {
        assert_eq!(sample, 64 * 64, "тёмный край x={x}");
    }
    // Однородная середина (400) во внутренней области (далеко от ступенек y=4/16):
    // должна вернуться к 400 * 64 = 25600 с малым допуском fp16 (≤ 96 из 65535 ≈ 1.5 отсчёта 10-бит),
    // и БЕЗ перекоса R/G/B (при неснятых WB×2 и LSC погрешность была бы > 20000!).
    for y in 7..13_usize {
        for x in 4..(width as usize - 4) {
            let v = exported_u16[y * width as usize + x];
            let err = v.abs_diff(400 * 64);
            assert!(
                err <= 96,
                "несогласованный WB/LSC при ({x},{y}): {v} вместо {} (Δ={err})",
                400 * 64
            );
        }
    }
    // Яркий свет (y >= 19, внутри без границы): R и B клиппировались по WB, поэтому raw_fallback
    // сохраняет точный исходный отсчёт 940 * 64 = 60160 вместо клиппированного красного!
    let r_bright = exported_u16[20 * width as usize + 10];
    let g_bright = exported_u16[20 * width as usize + 11];
    let b_bright = exported_u16[21 * width as usize + 11];
    assert_eq!(r_bright, 940 * 64, "красный пересвет должен вернуться из raw_fallback");
    assert_eq!(b_bright, 940 * 64, "синий пересвет должен вернуться из raw_fallback");
    assert!(g_bright.abs_diff(940 * 64) <= 128, "зелёный пересвет: {g_bright}");

    assert_no_validation_errors(&context);
}
