//! Проверка продуктового демозаика `PhotoDemosaic::HamiltonAdams5x5` и входа `CleanedPhotoMosaic` (DN8, DN83):
//! * умолчание `PhotoConfig` — `HamiltonAdams5x5` с меньшим ореолом (4) и 4 рабочими плоскостями f32;
//! * линейный RGB совмещается с CPU-эталоном `isp-model::demosaic::candidates` (Δ < 1e-5);
//! * полосы разной высоты (`2`, `6`, `12`, `32`, `4096`) дают бит-в-бит равный снимок и для `Raw`, и для `CleanedPhotoMosaic`;
//! * отрицательные выбросы `RGBA16F` около чёрного обрезаются в 0 без NaN/переполнения, а чужой CFA отвергается.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod photo_support;
mod quality_support;

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking_traced;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw16;
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::cfa::BayerPattern;
use isp_model::demosaic::candidates::{DemosaicCandidate, demosaic_candidate};
use isp_model::pipeline::run_reference;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage};
use isp_vulkan::photo::{
    CleanedPhotoMosaic, DevelopCleanedRequest, DevelopRequest, PhotoConfig, PhotoDemosaic, PhotoError, PhotoGpuPoint,
    PhotoGpuTimingCollect, RawCapturer, RgbaReadback, SliceOutcome, max_region_rows_for_halo,
    plan_development_with_halo,
};
use isp_vulkan::quality::StreamGeneration;
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, OutputAllocation, ViewfinderFrontFrame, ViewfinderFrontPass,
    ViewfinderFrontPassConfig, ViewfinderGeometry,
};
use photo_support::{
    Placement, SourceKind, capture, compare_rgba, crop_in_buffer, develop_with, developer_for, ha_developer_for,
    into_gpu_error, read_planes, upload, zone_plate_frame,
};
use quality_support::{assert_no_validation_errors, gpu_context_or_skip, max_rgb_difference};
use still_contract::shot::StillRotation;

#[test]
fn default_photo_config_selects_hamilton_adams_and_allocates_four_planes() {
    let default = PhotoConfig::default();
    assert_eq!(default.demosaic, PhotoDemosaic::HamiltonAdams5x5);
    assert_eq!(PhotoDemosaic::HamiltonAdams5x5.halo(), 4);
    assert_eq!(PhotoDemosaic::MenonReference.halo(), 12);
    assert_eq!(PhotoDemosaic::HamiltonAdams5x5.max_region_rows(256), 266);
    assert_eq!(max_region_rows_for_halo(256, 4), 266);

    let Some(context) = gpu_context_or_skip() else { return };
    let ha_dev = ha_developer_for(&context, 256, 4096);
    let menon_dev = developer_for(&context, 256, 4096);
    assert_eq!(ha_dev.plane_memory_bytes(), 4096 * 266 * 4 * 4);
    assert_eq!(menon_dev.plane_memory_bytes(), 4096 * 282 * 4 * 7);
    assert!(ha_dev.plane_memory_bytes() < menon_dev.plane_memory_bytes() * 6 / 10);
}

#[test]
fn hamilton_adams_from_raw_matches_cpu_reference_and_slices_are_bit_identical() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut capturer = RawCapturer::new(&context, &PhotoConfig::default()).unwrap();

    for pattern in [
        BayerPattern::RGGB,
        BayerPattern::BGGR,
        BayerPattern::GRBG,
        BayerPattern::GBRG,
    ] {
        let frame = zone_plate_frame(96, 80, pattern);
        let cpu_wb = run_reference(&frame.raw, &frame.params).unwrap().white_balanced;
        let cpu_rgb = demosaic_candidate(&cpu_wb, DemosaicCandidate::HamiltonAdams);

        let gpu_frame = upload(&context, &frame.raw, SourceKind::Raw16, Placement::PADDED);
        let captured = capture(&context, &mut capturer, &gpu_frame);
        let crop = crop_in_buffer(gpu_frame.valid_area, 0, 0, 96, 80);

        let develop_with_rows = |slice_rows| {
            let mut dev = ha_developer_for(&context, slice_rows, 96);
            let plan = plan_development_with_halo(
                captured.size(),
                PixelRect {
                    left: 0,
                    top: 0,
                    size: crop.size,
                },
                slice_rows,
                PhotoDemosaic::HamiltonAdams5x5.halo(),
            )
            .unwrap();
            let mut linear = Vec::new();
            let developed = develop_with(
                &context,
                &mut dev,
                &DevelopRequest {
                    raw: &captured,
                    params: &frame.params,
                    crop,
                    readback: RgbaReadback::NotNeeded,
                    rotation: StillRotation::None,
                    flip: Default::default(),
                },
                |dev, idx| {
                    let Some(slice) = plan.slices.get(idx).copied() else {
                        return;
                    };
                    let planes = read_planes(
                        dev.linear_rgb_planes().unwrap(),
                        (plan.region_width * slice.region_rows) as usize,
                    );
                    for row in slice.first_output_row..slice.first_output_row + slice.output_rows {
                        let start = (row * plan.region_width + plan.window_left) as usize;
                        linear.extend_from_slice(&planes[start..start + 96]);
                    }
                },
            );
            (linear, developed.image_rgba)
        };

        let (whole_linear, whole_rgba) = develop_with_rows(4096);
        let (diff, (dx, dy)) = max_rgb_difference(&whole_linear, cpu_rgb.pixels(), 96);
        assert!(
            diff < 1e-5,
            "HA GPU vs CPU {pattern:?}: max |Δ| = {diff:e} в ({dx}, {dy})"
        );

        for slice_rows in [2, 6, 12, 32] {
            let (sliced_linear, sliced_rgba) = develop_with_rows(slice_rows);
            let (slice_diff, _) = max_rgb_difference(&sliced_linear, &whole_linear, 96);
            assert_eq!(
                slice_diff, 0.0,
                "{pattern:?}/slice_rows={slice_rows}: линейный RGB отличается"
            );
            let rgba_diff = compare_rgba(&sliced_rgba, &whole_rgba, 96);
            assert_eq!(
                rgba_diff.max_abs, 0,
                "{pattern:?}/slice_rows={slice_rows}: {rgba_diff:?}"
            );
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn cleaned_mosaic_develops_bit_identical_across_slices_clamps_negatives_and_rejects_bad_cfa() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut frame = zone_plate_frame(64, 48, BayerPattern::BGGR);
    // Верхние 12 строк делаем строго ниже уровня чёрного (= 0 при black > 0), чтобы front pass
    // записал отрицательные значения в RGBA16F cell_image (SignedBelowBlack).
    let mut samples = frame.raw.samples().to_vec();
    for sample in &mut samples[..64 * 12] {
        *sample = 0;
    }
    frame.raw = isp_model::image::RawMosaic::new(PixelSize::new(64, 48), BayerPattern::BGGR, samples).unwrap();

    let synth = SyntheticRaw16::new(&context, 64, 48, frame.raw.samples()).unwrap();
    let source = synth.source();
    let front_cfg = ViewfinderFrontPassConfig {
        output_storage: FrontPassOutputStorage::CellImageDn,
        ..ViewfinderFrontPassConfig::default()
    };
    let mut front = ViewfinderFrontPass::new(&context, &front_cfg).unwrap();
    let cleaned = CleanedPhotoMosaic::new(&context, PixelSize::new(64, 48), BayerPattern::BGGR).unwrap();
    assert_eq!(cleaned.size_bytes(), 32 * 24 * 8);

    let geometry = ViewfinderGeometry {
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(64, 48),
        },
        crop: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(64, 48),
        },
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };

    let mut front_params = frame.params.clone();
    front_params.demosaic = isp_model::demosaic::DemosaicMethod::Preview;
    run_one_shot_blocking_traced(&context, |cb| {
        source.record_acquire_for(&context, cb, ConsumerStage::Compute);
        let mosaic = front
            .record_with_mosaic_stage(
                cb,
                &ViewfinderFrontFrame {
                    source: &source,
                    params: &front_params,
                    geometry,
                    awb_mode: FrontPassAwbMode::Skip,
                    frame_slot: 0,
                    stream: StreamGeneration(1),
                    sequence: 1,
                },
                isp_vulkan::quality::MosaicStageSlot::Empty,
            )
            .map_err(|e| gpu_vulkan::error::GpuError::InvalidArgument { what: e.to_string() })?;
        let CleanedMosaic::Ready(ready) = mosaic else {
            panic!("передний проход должен отдать готовую мозаику");
        };
        let CleanedMosaicStorage::CellImageDn(cell) = ready.storage else {
            panic!("ожидался ячейковый выход CellImageDn");
        };
        cell.image().record_copy_to(
            cb,
            StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
            cleaned.image(),
            StorageImagePreviousUse::NotUsedYet,
            ConsumerStage::Compute,
        )?;
        source.record_release_for(&context, cb, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();

    let crop = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(64, 48),
    };
    let develop_cleaned = |slice_rows| {
        let mut dev = ha_developer_for(&context, slice_rows, 64);
        let req = DevelopCleanedRequest {
            cleaned: &cleaned,
            params: &frame.params,
            crop_in_valid: crop,
            readback: RgbaReadback::ForJpeg,
            rotation: StillRotation::None,
            flip: Default::default(),
        };
        let start = dev.begin_cleaned(&req).unwrap();
        loop {
            let mut outcome = None;
            let run = run_one_shot_blocking_traced(&context, |cb| {
                outcome = Some(dev.record_next_slice(cb).map_err(into_gpu_error)?);
                Ok(())
            })
            .unwrap();
            match outcome.unwrap() {
                SliceOutcome::Finished => break,
                SliceOutcome::Recorded { .. } => {
                    dev.note_slice_submitted(&run.work).unwrap();
                    dev.slice_completed(&run.proof).unwrap();
                }
            }
        }
        let mut photo = dev.finish().unwrap();
        let host = photo.take_host_rgba8().unwrap();
        let rgba = host.rgba_bytes().to_vec();
        assert_eq!(rgba.len(), 64 * 48 * 4);
        assert!(start.slice_count >= 2);
        rgba
    };

    let whole = develop_cleaned(4096);
    let sliced = develop_cleaned(6);
    let diff = compare_rgba(&sliced, &whole, 64);
    assert_eq!(diff.max_abs, 0, "cleaned HA slice=6 vs 4096: {diff:?}");

    // Верхние строки, где отсчёты < чёрного (отрицательные DN), зажаты в 0 (RGBA [0, 0, 0, 255]).
    for px_idx in 0..(64 * 8) {
        let off = px_idx * 4;
        assert_eq!(
            &whole[off..off + 4],
            &[0, 0, 0, 255],
            "отрицательный DN около чёрного должен зажаться в 0 (пиксель #{px_idx})"
        );
    }
    assert!(
        whole.iter().any(|&v| v > 20),
        "освещённая часть кадра не должна обнулиться"
    );

    // Чужой CFA отвергается до выделений.
    let wrong_cfa = zone_plate_frame(64, 48, BayerPattern::RGGB);
    let mut dev = ha_developer_for(&context, 16, 64);
    let err = dev
        .begin_cleaned(&DevelopCleanedRequest {
            cleaned: &cleaned,
            params: &wrong_cfa.params,
            crop_in_valid: crop,
            readback: RgbaReadback::NotNeeded,
            rotation: StillRotation::None,
            flip: Default::default(),
        })
        .unwrap_err();
    assert!(matches!(err, PhotoError::InvalidInput { .. }), "{err:?}");
    assert_no_validation_errors(&context);
}

#[test]
fn hamilton_adams_timings_report_single_demosaic_pass() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut capturer = RawCapturer::new(&context, &PhotoConfig::default()).unwrap();
    let frame = zone_plate_frame(64, 48, BayerPattern::RGGB);
    let gpu_frame = upload(&context, &frame.raw, SourceKind::Raw16, Placement::PADDED);
    let captured = capture(&context, &mut capturer, &gpu_frame);
    let crop = crop_in_buffer(gpu_frame.valid_area, 0, 0, 64, 48);

    let mut dev = ha_developer_for(&context, 16, 64);
    dev.enable_gpu_timing().unwrap();
    let _ = develop_with(
        &context,
        &mut dev,
        &DevelopRequest {
            raw: &captured,
            params: &frame.params,
            crop,
            readback: RgbaReadback::NotNeeded,
            rotation: StillRotation::None,
            flip: Default::default(),
        },
        |_, _| {},
    );
    match dev.collect_gpu_timing().unwrap() {
        PhotoGpuTimingCollect::Ready(timings) => {
            let labels: Vec<&'static str> = timings.spans.iter().map(|(label, _)| *label).collect();
            assert_eq!(labels, PhotoGpuPoint::span_labels_for(PhotoDemosaic::HamiltonAdams5x5));
            assert!(labels.contains(&"hamilton_adams"));
        }
        PhotoGpuTimingCollect::Unsupported => {}
        other => panic!("неожиданный итог меток HA: {other:?}"),
    }
}
