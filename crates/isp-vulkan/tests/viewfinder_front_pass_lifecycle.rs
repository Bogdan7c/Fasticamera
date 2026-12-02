//! GPU-тесты жизненного цикла продуктового переднего прохода (`ViewfinderFrontPass`) и кэша вариантов
//! `ViewfinderIsp` на пути `CleanedMosaic` (сессия 08 `denoise`, RADV + полная validation).
//!
//! Проверяет:
//! 1. Явные отказы `Absent` / `NotReady` / `StreamMismatch` и `note_frame_not_submitted` до записи команд GPU.
//! 2. Ноль компиляций пайплайнов посреди сессии (`created_in_frame`, `evicted == 0`) при смене основ тона, зума
//!    (переход `SingleTilePerGroup ↔ General`), `AwbMode`, пути `Fused ↔ CleanedMosaic` и смене `valid_area` (объектив)
//!    с освобождением выведенной плоскости после fence (`retired_planes_count == 0`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_arguments,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod plane_support;
mod viewfinder_support;

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::params::IspParams;
use isp_model::statistics::AwbStatistics;
use isp_model::tone::aces::AcesSettings;
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::base::ToneBase;
use isp_model::tone::filmic::FilmicSettings;
use isp_vulkan::normalized_plane::{CleanedMosaic, NormalizedPlaneError};
use isp_vulkan::quality::{MosaicStageSlot, StreamGeneration};
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, IspStageSet, OutputAllocation, VariantPrewarm, ViewfinderCleanedFrame, ViewfinderError,
    ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry, ViewfinderIsp,
    ViewfinderIspConfig, ViewfinderStorageFormat,
};
use plane_support::plane_stages;
use viewfinder_support::{
    GpuSource, ParamsSpec, RawFrame, RunRequest, SourceLayout, ViewfinderRun, assert_no_validation_errors,
    gpu_context_or_skip, readback, record_and_submit, test_config,
};

const VALID_AREA: PixelRect = PixelRect {
    left: 4,
    top: 2,
    size: PixelSize::new(64, 48),
};
const BUFFER_WIDTH: u32 = 72;
const BUFFER_HEIGHT: u32 = 56;
const CROP: PixelRect = PixelRect {
    left: 10,
    top: 6,
    size: PixelSize::new(48, 36),
};

fn all_tone_bases() -> [ToneBase; 4] {
    [
        ToneBase::Legacy,
        ToneBase::Agx(AgxSettings::default()),
        ToneBase::Aces(AcesSettings::default()),
        ToneBase::Filmic(FilmicSettings::default()),
    ]
}

fn padded_frame(spec: &ParamsSpec) -> RawFrame {
    let inner = RawFrame::from_linear(
        VALID_AREA.size.width,
        VALID_AREA.size.height,
        spec.pattern,
        spec.levels(),
        |x, y, c| 0.04 + 0.004 * (x + y) as f64 + 0.03 * (c as f64),
    );
    RawFrame::from_fn(BUFFER_WIDTH, BUFFER_HEIGHT, spec.pattern, |x, y, _| {
        let inside_x = (VALID_AREA.left..VALID_AREA.left + VALID_AREA.size.width).contains(&x);
        let inside_y = (VALID_AREA.top..VALID_AREA.top + VALID_AREA.size.height).contains(&y);
        if inside_x && inside_y {
            inner.samples[((y - VALID_AREA.top) * VALID_AREA.size.width + (x - VALID_AREA.left)) as usize]
        } else {
            1023
        }
    })
}

fn front_config_matching(isp: &ViewfinderIspConfig) -> ViewfinderFrontPassConfig {
    ViewfinderFrontPassConfig {
        frame_slots: isp.frame_slots,
        awb_statistics: isp.awb_statistics,
        lens_shading_map: isp.lens_shading_map,
        largest_mosaic: isp.largest_mosaic,
        ..ViewfinderFrontPassConfig::default()
    }
}

fn run_split_frame(
    context: &GpuContext,
    front: &mut ViewfinderFrontPass,
    isp: &mut ViewfinderIsp,
    source: &MosaicSource,
    params: &IspParams,
    display: DisplayColorSpace,
    geometry: ViewfinderGeometry,
    awb_mode: FrontPassAwbMode,
    stream: StreamGeneration,
    sequence: u64,
) -> (ViewfinderRun, Option<AwbStatistics>) {
    run_one_shot_blocking(context, |command_buffer| {
        source.record_acquire_for(context, command_buffer, ConsumerStage::Compute);
        let mosaic = front
            .record_with_mosaic_stage(
                command_buffer,
                &ViewfinderFrontFrame {
                    source,
                    params,
                    geometry,
                    awb_mode,
                    frame_slot: 0,
                    stream,
                    sequence,
                },
                MosaicStageSlot::Empty,
            )
            .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                what: format!("front: {error}"),
            })?;
        isp.record_from_cleaned_mosaic(
            command_buffer,
            &ViewfinderCleanedFrame {
                mosaic,
                expected_stream: stream,
                params,
                geometry,
                display_color_space: display,
                stages: plane_stages(),
                frame: BackdropFrameNumber(sequence.max(1)),
                frame_slot: 0,
                reader: ConsumerStage::Fragment,
            },
        )
        .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
            what: format!("isp: {error}"),
        })?;
        source.record_release_for(context, command_buffer, ConsumerStage::Compute);
        Ok(())
    })
    .unwrap();
    let front_report = front.collect(0).unwrap();
    let isp_run = readback(isp, 0);
    (isp_run, front_report.awb_statistics)
}

#[test]
fn cleaned_mosaic_refusals_and_not_submitted_preserve_state_and_commands() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let isp_config = test_config(ViewfinderStorageFormat::PreferTenBitUnorm);
    let mut front = ViewfinderFrontPass::new(&context, &front_config_matching(&isp_config)).unwrap();
    let mut isp = ViewfinderIsp::new(&context, &isp_config).unwrap();

    let spec = ParamsSpec::default();
    let params = spec.build();
    let geometry = ViewfinderGeometry {
        valid_area: VALID_AREA,
        crop: CROP,
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    let raw = padded_frame(&spec);
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);

    // 1. Absent до первой записи плоскости.
    assert!(matches!(front.current_cleaned_mosaic(), CleanedMosaic::Absent));
    run_one_shot_blocking(&context, |cb| {
        let err = isp
            .record_from_cleaned_mosaic(
                cb,
                &ViewfinderCleanedFrame {
                    mosaic: front.current_cleaned_mosaic(),
                    expected_stream: StreamGeneration(1),
                    params: &params,
                    geometry,
                    display_color_space: spec.display(),
                    stages: plane_stages(),
                    frame: BackdropFrameNumber(1),
                    frame_slot: 0,
                    reader: ConsumerStage::Fragment,
                },
            )
            .unwrap_err();
        assert_eq!(err, ViewfinderError::NormalizedPlane(NormalizedPlaneError::Absent));
        assert_eq!(isp.variant_stats().created_in_frame, 0, "отказ до создания пайплайна");
        Ok(())
    })
    .unwrap();

    // 2. Включённая AwbStatistics отвергается для CleanedMosaic.
    run_one_shot_blocking(&context, |cb| {
        let err = isp
            .record_from_cleaned_mosaic(
                cb,
                &ViewfinderCleanedFrame {
                    mosaic: CleanedMosaic::Absent,
                    expected_stream: StreamGeneration(1),
                    params: &params,
                    geometry,
                    display_color_space: spec.display(),
                    stages: IspStageSet::ALL,
                    frame: BackdropFrameNumber(1),
                    frame_slot: 0,
                    reader: ConsumerStage::Fragment,
                },
            )
            .unwrap_err();
        assert_eq!(err, ViewfinderError::AwbStatisticsNeedCameraSource);
        Ok(())
    })
    .unwrap();

    // 3. Запись в передний проход даёт Ready для StreamGeneration(1), затем StreamMismatch для (2).
    let _ = run_split_frame(
        &context,
        &mut front,
        &mut isp,
        &gpu_source.source(),
        &params,
        spec.display(),
        geometry,
        FrontPassAwbMode::Compute,
        StreamGeneration(1),
        1,
    );
    let created_before_refusals = isp.variant_stats().created_in_frame;
    run_one_shot_blocking(&context, |cb| {
        let err = isp
            .record_from_cleaned_mosaic(
                cb,
                &ViewfinderCleanedFrame {
                    mosaic: front.current_cleaned_mosaic(),
                    expected_stream: StreamGeneration(2),
                    params: &params,
                    geometry,
                    display_color_space: spec.display(),
                    stages: plane_stages(),
                    frame: BackdropFrameNumber(2),
                    frame_slot: 0,
                    reader: ConsumerStage::Fragment,
                },
            )
            .unwrap_err();
        assert_eq!(
            err,
            ViewfinderError::NormalizedPlane(NormalizedPlaneError::StreamMismatch {
                expected: StreamGeneration(2),
                actual: StreamGeneration(1),
            })
        );
        Ok(())
    })
    .unwrap();

    // 4. Неотправленный кадр (`note_frame_not_submitted`) сбрасывает плоскость в NotReady и снимает AWB.
    front.note_frame_not_submitted(0);
    assert!(matches!(front.current_cleaned_mosaic(), CleanedMosaic::NotReady));
    run_one_shot_blocking(&context, |cb| {
        let err = isp
            .record_from_cleaned_mosaic(
                cb,
                &ViewfinderCleanedFrame {
                    mosaic: front.current_cleaned_mosaic(),
                    expected_stream: StreamGeneration(1),
                    params: &params,
                    geometry,
                    display_color_space: spec.display(),
                    stages: plane_stages(),
                    frame: BackdropFrameNumber(3),
                    frame_slot: 0,
                    reader: ConsumerStage::Fragment,
                },
            )
            .unwrap_err();
        assert_eq!(err, ViewfinderError::NormalizedPlane(NormalizedPlaneError::NotReady));
        assert_eq!(isp.variant_stats().created_in_frame, created_before_refusals);
        Ok(())
    })
    .unwrap();
    let collected = front.collect(0).unwrap();
    assert_eq!(collected.awb_statistics, None, "отменённый слот не читает AWB");

    drop((gpu_source, front, isp));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn zero_mid_session_compilations_across_tone_bases_zoom_and_lens_changes() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();

    let mut isp_config = test_config(ViewfinderStorageFormat::PreferTenBitUnorm);
    isp_config.variant_prewarm = VariantPrewarm::OnRenderThread;
    isp_config.largest_mosaic = isp_vulkan::viewfinder::LargestMosaicConfig {
        width: 256,
        height: 192,
    };
    let mut front = ViewfinderFrontPass::new(&context, &front_config_matching(&isp_config)).unwrap();
    let mut isp = ViewfinderIsp::new(&context, &isp_config).unwrap();

    let spec = ParamsSpec::default();
    let raw_small = padded_frame(&spec);
    let gpu_small = GpuSource::new(&context, &raw_small, SourceLayout::Raw16);
    let large_area = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(256, 192),
    };
    let raw_large = RawFrame::from_fn(256, 192, spec.pattern, |x, y, _| 200 + ((x + y) % 500) as u16);
    let gpu_large = GpuSource::new(&context, &raw_large, SourceLayout::Raw16);

    // Прогреваем семейство CleanedMosaic и семейство Fused по одному кадру (оба пути в кэше 64).
    let base_params = spec.build();
    let geom_small = ViewfinderGeometry {
        valid_area: VALID_AREA,
        crop: CROP,
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    let _ = run_split_frame(
        &context,
        &mut front,
        &mut isp,
        &gpu_small.source(),
        &base_params,
        spec.display(),
        geom_small,
        FrontPassAwbMode::Compute,
        StreamGeneration(1),
        1,
    );
    let fused_warmup = RunRequest {
        raw: &raw_small,
        layout: SourceLayout::Raw16,
        params: &base_params,
        geometry: geom_small,
        display: spec.display(),
        stages: IspStageSet::ALL,
    };
    record_and_submit(
        &context,
        &mut isp,
        &fused_warmup,
        &gpu_small.source(),
        0,
        BackdropFrameNumber(2),
    );
    let _ = isp.collect(0).unwrap();

    let created_after_warmup = isp.variant_stats().created_in_frame;
    assert_eq!(
        isp.variant_stats().evicted,
        0,
        "не должно быть вытеснений после прогрева обоих семейств"
    );

    // 1. Все 4 основы тона × AWB Compute/Skip на CleanedMosaic.
    for base in all_tone_bases() {
        let params = ParamsSpec {
            tone_base: base,
            ..spec
        }
        .build();
        for awb_mode in [FrontPassAwbMode::Compute, FrontPassAwbMode::Skip] {
            let _ = run_split_frame(
                &context,
                &mut front,
                &mut isp,
                &gpu_small.source(),
                &params,
                spec.display(),
                geom_small,
                awb_mode,
                StreamGeneration(1),
                3,
            );
            assert_eq!(isp.variant_stats().created_in_frame, created_after_warmup);
        }
    }

    // 2. Смена объектива (valid_area 64×48 -> 256×192) + смена зума (full SingleTile -> zoom General).
    let initial_plane_bytes = front.plane_memory_bytes();
    let geom_large_full = ViewfinderGeometry {
        valid_area: large_area,
        crop: large_area,
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    let _ = run_split_frame(
        &context,
        &mut front,
        &mut isp,
        &gpu_large.source(),
        &base_params,
        spec.display(),
        geom_large_full,
        FrontPassAwbMode::Compute,
        StreamGeneration(2),
        4,
    );
    assert!(front.plane_memory_bytes() > initial_plane_bytes);
    assert_eq!(
        front.retired_planes_count(),
        0,
        "collect(0) уже освободил старую плоскость"
    );
    assert_eq!(isp.variant_stats().created_in_frame, created_after_warmup);

    let geom_large_zoom = ViewfinderGeometry {
        valid_area: large_area,
        crop: PixelRect {
            left: 28,
            top: 24,
            size: PixelSize::new(200, 144),
        },
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };
    let _ = run_split_frame(
        &context,
        &mut front,
        &mut isp,
        &gpu_large.source(),
        &base_params,
        spec.display(),
        geom_large_zoom,
        FrontPassAwbMode::Compute,
        StreamGeneration(2),
        5,
    );
    assert_eq!(isp.variant_stats().created_in_frame, created_after_warmup);
    assert_eq!(isp.variant_stats().evicted, 0);

    // Проверка на обратную смену + выход Fused: тоже 0 компиляций.
    record_and_submit(
        &context,
        &mut isp,
        &fused_warmup,
        &gpu_small.source(),
        0,
        BackdropFrameNumber(6),
    );
    let _ = isp.collect(0).unwrap();
    assert_eq!(isp.variant_stats().created_in_frame, created_after_warmup);

    drop((gpu_small, gpu_large, front, isp));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
