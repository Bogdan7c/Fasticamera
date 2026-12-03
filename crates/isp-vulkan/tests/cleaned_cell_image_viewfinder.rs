//! GPU-тесты ячейкового выхода `FrontPassOutputStorage::CellImageDn` (`RGBA16F`, `DN 0..1024`)
//! в паре с `ViewfinderIsp::record_from_cleaned_mosaic` (`SourceKind::CleanedCellImage`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod plane_support;
mod viewfinder_support;

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::{read_storage_image_rgba, run_one_shot_blocking};
use gpu_vulkan::storage_image::StorageImagePreviousUse;
use isp_model::cfa::BayerPattern;
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::base::ToneBase;
use isp_vulkan::normalized_plane::{CleanedMosaic, CleanedMosaicStorage, NormalizedPlaneError};
use isp_vulkan::quality::{MosaicStageSlot, NeighbourStagePlanes, StreamGeneration};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, IspStageSet, OutputAllocation, ViewfinderCleanedFrame, ViewfinderError,
    ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry, ViewfinderIsp,
    ViewfinderIspConfig, ViewfinderStorageFormat,
};
use lens_shading_support::{asymmetric_map, with_map};
use plane_support::plane_stages;
use viewfinder_support::{
    GpuSource, ONE_LSB, ParamsSpec, RawFrame, RunRequest, SourceLayout, assert_no_validation_errors,
    gpu_context_or_skip, measure_parity_with_pixels, readback, record_and_submit, test_config,
};

const VALID_AREA: PixelRect = PixelRect {
    left: 4,
    top: 2,
    size: PixelSize::new(64, 48),
};
const CROP: PixelRect = PixelRect {
    left: 10,
    top: 6,
    size: PixelSize::new(48, 36),
};

fn cell_front_config(isp: &ViewfinderIspConfig) -> ViewfinderFrontPassConfig {
    ViewfinderFrontPassConfig {
        frame_slots: isp.frame_slots,
        awb_statistics: isp.awb_statistics,
        lens_shading_map: isp.lens_shading_map,
        largest_mosaic: isp.largest_mosaic,
        output_storage: FrontPassOutputStorage::CellImageDn,
        ..ViewfinderFrontPassConfig::default()
    }
}

fn scene_light(x: u32, y: u32, channel: usize) -> f64 {
    let (width, height) = (VALID_AREA.size.width, VALID_AREA.size.height);
    let gx = f64::from(x) / f64::from(width - 1);
    let gy = f64::from(y) / f64::from(height - 1);
    0.04 + 0.35 * gx + 0.25 * gy + 0.02 * channel as f64
}

fn test_frame(spec: &ParamsSpec) -> RawFrame {
    let inner = RawFrame::from_linear(
        VALID_AREA.size.width,
        VALID_AREA.size.height,
        spec.pattern,
        spec.levels(),
        scene_light,
    );
    RawFrame::from_fn(72, 56, spec.pattern, |x, y, _| {
        let in_x = (VALID_AREA.left..VALID_AREA.left + VALID_AREA.size.width).contains(&x);
        let in_y = (VALID_AREA.top..VALID_AREA.top + VALID_AREA.size.height).contains(&y);
        if in_x && in_y {
            inner.samples[((y - VALID_AREA.top) * VALID_AREA.size.width + (x - VALID_AREA.left)) as usize]
        } else {
            1023
        }
    })
}

#[test]
fn cell_image_front_pass_matches_fused_viewfinder_and_preserves_signed_below_black() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let isp_config = test_config(ViewfinderStorageFormat::PreferTenBitUnorm);
    let front_cfg = cell_front_config(&isp_config);
    let mut front = ViewfinderFrontPass::new(&context, &front_cfg).unwrap();
    let mut split_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let mut fused_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let shading_map = asymmetric_map(17, 13);
    let mut sequence = 1_u64;

    assert!(matches!(front.current_cleaned_mosaic(), CleanedMosaic::Absent));

    for base in [ToneBase::Legacy, ToneBase::Agx(AgxSettings::default())] {
        for layout in [SourceLayout::Raw16, SourceLayout::Raw10 { padding_bytes: 12 }] {
            let spec = ParamsSpec {
                pattern: BayerPattern::RGGB,
                tone_base: base,
                black: [120.0; 4],
                ..ParamsSpec::default()
            };
            let raw = test_frame(&spec);
            let params = with_map(&spec.build(), &shading_map);
            let geometry = ViewfinderGeometry {
                valid_area: VALID_AREA,
                crop: CROP,
                sensor_orientation: SensorOrientation::Degrees90,
                allocation: OutputAllocation::Exact,
            };
            let gpu_source = GpuSource::new(&context, &raw, layout);

            run_one_shot_blocking(&context, |cmd| {
                gpu_source
                    .source()
                    .record_acquire_for(&context, cmd, ConsumerStage::Compute);
                let mosaic = front
                    .record_with_mosaic_stage(
                        cmd,
                        &ViewfinderFrontFrame {
                            source: &gpu_source.source(),
                            params: &params,
                            geometry,
                            awb_mode: FrontPassAwbMode::Compute,
                            frame_slot: 0,
                            stream: StreamGeneration(7),
                            sequence,
                        },
                        MosaicStageSlot::Empty,
                    )
                    .unwrap();
                split_isp
                    .record_from_cleaned_mosaic(
                        cmd,
                        &ViewfinderCleanedFrame {
                            mosaic,
                            expected_stream: StreamGeneration(7),
                            params: &params,
                            geometry,
                            display_color_space: spec.display(),
                            stages: plane_stages(),
                            frame: BackdropFrameNumber(sequence),
                            frame_slot: 0,
                            reader: ConsumerStage::Fragment,
                        },
                    )
                    .unwrap();
                gpu_source
                    .source()
                    .record_release_for(&context, cmd, ConsumerStage::Compute);
                Ok(())
            })
            .unwrap();

            let front_report = front.collect(0).unwrap();
            let split_run = readback(&mut split_isp, 0);

            let fused_req = RunRequest {
                raw: &raw,
                layout,
                params: &params,
                geometry,
                display: spec.display(),
                stages: IspStageSet::ALL,
            };
            record_and_submit(
                &context,
                &mut fused_isp,
                &fused_req,
                &gpu_source.source(),
                0,
                BackdropFrameNumber(sequence),
            );
            let fused_report = fused_isp.collect(0).unwrap();
            let fused_run = readback(&mut fused_isp, 0);

            let fused_rgb: Vec<[f32; 3]> = fused_run.pixels.iter().map(|p| [p[0], p[1], p[2]]).collect();
            let parity = measure_parity_with_pixels(&split_run, fused_run.width, fused_run.height, &fused_rgb);
            // fp16 DN 0..1024 добавляет не более 2 LSB квантования к выходу видоискателя.
            assert!(parity.max_abs <= 2.0 * ONE_LSB, "split vs fused parity={parity:?}");
            assert_eq!(front_report.awb_statistics, fused_report.awb_statistics);

            let expected_bytes = u64::from(VALID_AREA.size.width / 2) * u64::from(VALID_AREA.size.height / 2) * 8;
            assert_eq!(front.plane_memory_bytes(), expected_bytes);
            sequence += 1;
        }
    }

    // Проверяем реальное сохранение отрицательных отсчётов (< 0.0) в ячейковом RGBA16F при raw < black.
    let spec = ParamsSpec {
        black: [200.0; 4],
        ..ParamsSpec::default()
    };
    let params = spec.build();
    let dark_raw = RawFrame::from_fn(72, 56, spec.pattern, |x, _, _| if x < 36 { 150 } else { 260 });
    let dark_source = GpuSource::new(&context, &dark_raw, SourceLayout::Raw16);
    let geometry = ViewfinderGeometry {
        valid_area: VALID_AREA,
        crop: CROP,
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    run_one_shot_blocking(&context, |cmd| {
        dark_source
            .source()
            .record_acquire_for(&context, cmd, ConsumerStage::Compute);
        front
            .record_with_mosaic_stage(
                cmd,
                &ViewfinderFrontFrame {
                    source: &dark_source.source(),
                    params: &params,
                    geometry,
                    awb_mode: FrontPassAwbMode::Skip,
                    frame_slot: 0,
                    stream: StreamGeneration(8),
                    sequence,
                },
                MosaicStageSlot::Empty,
            )
            .unwrap();
        dark_source
            .source()
            .record_release_for(&context, cmd, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    front.collect(0).unwrap();

    let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
        panic!("ячейковая мозаика должна быть Ready");
    };
    assert!(cleaned.float_plane().is_none());
    assert_eq!(
        CleanedMosaic::Ready(cleaned)
            .resolve_for_stream(StreamGeneration(8))
            .unwrap_err(),
        NormalizedPlaneError::ExpectedFloatPlane
    );
    let cell_img = match cleaned.storage {
        CleanedMosaicStorage::CellImageDn(c) => c,
        _ => panic!("ожидалось CellImageDn"),
    };
    let texels = read_storage_image_rgba(
        cell_img.image(),
        StorageImagePreviousUse::SampledRead(ConsumerStage::Compute),
    )
    .unwrap();
    let neg_count = texels.iter().flat_map(|px| px.iter()).filter(|&&v| v < 0.0).count();
    let pos_count = texels.iter().flat_map(|px| px.iter()).filter(|&&v| v > 0.0).count();
    assert!(
        neg_count > 100 && pos_count > 100,
        "в RGBA16F ожидались отрицательные ({neg_count}) и положительные ({pos_count})"
    );

    assert!(matches!(
        CleanedMosaic::Ready(cleaned).resolve_storage_for_stream(StreamGeneration(999)),
        Err(NormalizedPlaneError::StreamMismatch { .. })
    ));
    front.note_frame_not_submitted(0);
    assert!(matches!(front.current_cleaned_mosaic(), CleanedMosaic::NotReady));

    drop((dark_source, fused_isp, split_isp, front));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn cell_image_config_rejects_neighbour_planes() {
    let cfg = ViewfinderFrontPassConfig {
        output_storage: FrontPassOutputStorage::CellImageDn,
        neighbour_stage_planes: NeighbourStagePlanes::Reserved,
        ..ViewfinderFrontPassConfig::default()
    };
    assert!(matches!(cfg.validate(), Err(ViewfinderError::InvalidConfig { .. })));
}
