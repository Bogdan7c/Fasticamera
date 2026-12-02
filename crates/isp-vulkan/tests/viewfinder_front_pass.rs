//! GPU-тесты продуктового переднего прохода (`ViewfinderFrontPass`) и сквозного пути через очищенную мозаику
//! (`ViewfinderIsp::record_from_cleaned_mosaic`, сессия 08 `denoise`, RADV + полная validation).
//!
//! Проверяет:
//! 1. Полный паритет картинки с прежним слитым проходом `ViewfinderIsp::record` (4 основы тона × RAW10/RAW16 ×
//!    виньетирование вкл/выкл × 4 раскладки Bayer × 4 ориентации): без карты с делителем 2^k — бит в бит,
//!    с асимметричной картой — не больше 1 кода 10 бит (`ErrorAllowance::Standard`).
//! 2. Знаковые значения ниже чёрного (`raw < black`, DN87): отрицательные `f32` реально сохраняются в буфере
//!    очищенной мозаики и обрезаются в 0 перед демозаиком так, что выход совпадает со слитым бит в бит.
//! 3. Паритет статистики AWB переднего прохода со слитым проходом и CPU-эталоном (`isp_model::compute_awb_statistics`)
//!    для обеих раскладок (`SingleTilePerGroup` и `General`), включая пересвеченные ячейки и отрицательные отсчёты.
//! 4. Явные отказы `Absent` / `NotReady` / `StreamMismatch` и `note_frame_not_submitted` до записи команд GPU.
//! 5. Ноль компиляций пайплайнов посреди сессии (`created_in_frame`, `evictions == 0`) при смене основ тона, зума
//!    (переход `SingleTilePerGroup ↔ General`), `AwbMode`, пути `Fused ↔ CleanedMosaic` и смене `valid_area` (объектив)
//!    с освобождением выведенной плоскости после fence (`retired_planes_count == 0`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_arguments,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod plane_support;
mod viewfinder_support;

use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use gpu_vulkan::backdrop::BackdropFrameNumber;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::cfa::BayerPattern;
use isp_model::params::IspParams;
use isp_model::statistics::{AwbStatistics, AwbStatisticsSettings, TileGrid};
use isp_model::tone::aces::AcesSettings;
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::base::ToneBase;
use isp_model::tone::filmic::FilmicSettings;
use isp_vulkan::normalized_plane::{CleanedMosaic, NormalizedPlaneError};
use isp_vulkan::quality::{MosaicStageSlot, StreamGeneration};
use isp_vulkan::viewfinder::{
    AwbGroupLayout, FrontPassAwbMode, IspStageSet, OutputAllocation, VariantPrewarm, ViewfinderCleanedFrame,
    ViewfinderError, ViewfinderFrontFrame, ViewfinderFrontPass, ViewfinderFrontPassConfig, ViewfinderGeometry,
    ViewfinderIsp, ViewfinderIspConfig, ViewfinderStorageFormat,
};
use lens_shading_support::{asymmetric_map, with_map};
use plane_support::{plane_stages, read_plane};
use viewfinder_support::{
    GpuSource, ONE_LSB, ParamsSpec, RawFrame, RunRequest, SourceLayout, ViewfinderRun, assert_no_validation_errors,
    cpu_awb_statistics, gpu_context_or_skip, measure_parity_with_pixels, readback, record_and_submit,
    reference_upright_in_valid_area, test_config,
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

const ALL_PATTERNS: [BayerPattern; 4] = [
    BayerPattern::RGGB,
    BayerPattern::BGGR,
    BayerPattern::GRBG,
    BayerPattern::GBRG,
];
const ALL_ORIENTATIONS: [SensorOrientation; 4] = [
    SensorOrientation::Degrees0,
    SensorOrientation::Degrees90,
    SensorOrientation::Degrees180,
    SensorOrientation::Degrees270,
];

fn all_tone_bases() -> [(&'static str, ToneBase); 4] {
    [
        ("legacy", ToneBase::Legacy),
        ("agx", ToneBase::Agx(AgxSettings::default())),
        ("aces", ToneBase::Aces(AcesSettings::default())),
        ("filmic", ToneBase::Filmic(FilmicSettings::default())),
    ]
}

fn scene_light(x: u32, y: u32, channel: usize) -> f64 {
    let (width, height) = (VALID_AREA.size.width, VALID_AREA.size.height);
    if x >= width - 12 && y >= height - 10 {
        return 1.3;
    }
    if x >= width - 20 {
        return 0.6 + 0.35 * f64::from(y) / f64::from(height - 1) + 0.01 * channel as f64;
    }
    let gradient = 0.5 * f64::from(x) / f64::from(width - 1) + 0.5 * f64::from(y) / f64::from(height - 1);
    let checker = f64::from((x / 3 + y / 3) % 2);
    0.03 + 0.25 * gradient + 0.04 * checker + 0.02 * channel as f64
}

fn padded_frame(spec: &ParamsSpec) -> RawFrame {
    let inner = RawFrame::from_linear(
        VALID_AREA.size.width,
        VALID_AREA.size.height,
        spec.pattern,
        spec.levels(),
        scene_light,
    );
    RawFrame::from_fn(BUFFER_WIDTH, BUFFER_HEIGHT, spec.pattern, |x, y, _| {
        let inside_x = (VALID_AREA.left..VALID_AREA.left + VALID_AREA.size.width).contains(&x);
        let inside_y = (VALID_AREA.top..VALID_AREA.top + VALID_AREA.size.height).contains(&y);
        if inside_x && inside_y {
            inner.samples[((y - VALID_AREA.top) * VALID_AREA.size.width + (x - VALID_AREA.left)) as usize]
        } else {
            // За пределами полезной области — шумный максимум: неверное чтение сразу испортит картинку и AWB.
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
fn full_parity_matrix_against_fused_viewfinder() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let isp_config = test_config(ViewfinderStorageFormat::PreferTenBitUnorm);
    let mut front = ViewfinderFrontPass::new(&context, &front_config_matching(&isp_config)).unwrap();
    let mut split_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let mut fused_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let shading_map = asymmetric_map(17, 13);
    let mut seq = 1_u64;

    for (base_name, base) in all_tone_bases() {
        for &layout in &[SourceLayout::Raw16, SourceLayout::Raw10 { padding_bytes: 12 }] {
            for shaded in [false, true] {
                for pattern in ALL_PATTERNS {
                    let mut spec = ParamsSpec {
                        pattern,
                        tone_base: base,
                        // Делитель 1024 = 2^10 при выключенном виньетировании даёт точное совпадение на RADV.
                        black: [64.0; 4],
                        white: if shaded { 1023.0 } else { 1088.0 },
                        ..ParamsSpec::default()
                    };
                    let raw = padded_frame(&spec);
                    let gpu_source = GpuSource::new(&context, &raw, layout);
                    let mut params = spec.build();
                    if shaded {
                        params = with_map(&params, &shading_map);
                    }
                    let display = spec.display();

                    for orientation in ALL_ORIENTATIONS {
                        let geometry = ViewfinderGeometry {
                            valid_area: VALID_AREA,
                            crop: CROP,
                            sensor_orientation: orientation,
                            allocation: OutputAllocation::Exact,
                        };
                        let fused_req = RunRequest {
                            raw: &raw,
                            layout,
                            params: &params,
                            geometry,
                            display,
                            stages: IspStageSet::ALL,
                        };
                        record_and_submit(
                            &context,
                            &mut fused_isp,
                            &fused_req,
                            &gpu_source.source(),
                            0,
                            BackdropFrameNumber(seq),
                        );
                        let fused_run = readback(&mut fused_isp, 0);
                        let (split_run, split_awb) = run_split_frame(
                            &context,
                            &mut front,
                            &mut split_isp,
                            &gpu_source.source(),
                            &params,
                            display,
                            geometry,
                            FrontPassAwbMode::Compute,
                            StreamGeneration(1),
                            seq,
                        );
                        let fused_as_ref: Vec<[f32; 3]> = fused_run
                            .pixels
                            .iter()
                            .map(|pixel| [pixel[0], pixel[1], pixel[2]])
                            .collect();
                        let parity = measure_parity_with_pixels(
                            &split_run,
                            fused_run.width,
                            fused_run.height,
                            &fused_as_ref,
                        );
                        assert!(
                            parity.nan_pixels.is_none(),
                            "NaN при {base_name} {layout:?} shaded={shaded} {pattern:?} {orientation:?}"
                        );
                        if !shaded {
                            assert_eq!(
                                parity.over_one_lsb, 0.0,
                                "без виньетирования ждём ≤ 1 кода: {base_name} {layout:?} {pattern:?} {orientation:?}: {parity:?}"
                            );
                            assert_eq!(
                                parity.max_abs, 0.0,
                                "без виньетирования и с делителем 2^k ждём бит-в-бит: {base_name} {layout:?} {pattern:?} {orientation:?}: {parity:?}"
                            );
                        } else {
                            let label = format!("{base_name} {layout:?} {pattern:?} {orientation:?}");
                            let one_code = ONE_LSB * 1.01;
                            assert!(
                                parity.over_one_lsb == 0.0 && parity.max_abs <= one_code,
                                "с картой 2×2 расхождение > 1 кода: {label}: {parity:?}"
                            );
                        }
                        assert_eq!(
                            fused_run.report.awb_statistics, split_awb,
                            "AWB {base_name} {layout:?} shaded={shaded} {pattern:?} {orientation:?}"
                        );
                        seq += 1;
                    }
                    let _ = &mut spec;
                }
            }
        }
    }
    drop((front, split_isp, fused_isp));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn signed_below_black_preserved_in_plane_and_clamped_before_demosaic() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    let isp_config = test_config(ViewfinderStorageFormat::PreferTenBitUnorm);
    let mut front = ViewfinderFrontPass::new(&context, &front_config_matching(&isp_config)).unwrap();
    let mut split_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let mut fused_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();

    let spec = ParamsSpec {
        black: [64.0; 4],
        white: 1088.0,
        pattern: BayerPattern::RGGB,
        tone_base: ToneBase::Agx(AgxSettings::default()),
        ..ParamsSpec::default()
    };
    let params = spec.build();
    // В каждой ячейке 2×2 левой половины: R и B положительны, один зелёный ниже чёрного (10 < 64), второй
    // выше чёрного (400 > 64) — это проверяет обрезку `< 0` именно ДО демозаика (усреднения двух зелёных),
    // а не случайный зажим в хвосте AgX; правая половина целиком положительна (100..900).
    let raw = RawFrame::from_fn(BUFFER_WIDTH, BUFFER_HEIGHT, spec.pattern, |x, y, _| {
        if x < BUFFER_WIDTH / 2 {
            match (x % 2, y % 2) {
                (1, 0) => 10,  // G1 < black (64)
                (0, 1) => 400, // G2 > black (64)
                _ => 500,
            }
        } else {
            100 + ((x * 17 + y * 31) % 800) as u16
        }
    });
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
    let geometry = ViewfinderGeometry {
        valid_area: VALID_AREA,
        crop: CROP,
        sensor_orientation: SensorOrientation::Degrees0,
        allocation: OutputAllocation::Exact,
    };

    let (split_run, _) = run_split_frame(
        &context,
        &mut front,
        &mut split_isp,
        &gpu_source.source(),
        &params,
        spec.display(),
        geometry,
        FrontPassAwbMode::Skip,
        StreamGeneration(1),
        1,
    );

    // 1. В плоскости очищенной мозаики отрицательные отсчёты реально живут (< 0.0, не обрезаны в 0).
    let CleanedMosaic::Ready(cleaned) = front.current_cleaned_mosaic() else {
        panic!("плоскость должна быть Ready");
    };
    let plane_values = read_plane(cleaned.plane.buffer());
    let negative_count = plane_values.iter().filter(|&&v| v < 0.0).count();
    let positive_count = plane_values.iter().filter(|&&v| v > 0.0).count();
    assert!(
        negative_count > 100 && positive_count > 100,
        "в плоскости ожидались и отрицательные ({negative_count}), и положительные ({positive_count}) отсчёты"
    );

    // 2. Перед демозаиком отрицательные зажимаются в 0: выход равен слитому проходу бит в бит.
    let fused_req = RunRequest {
        raw: &raw,
        layout: SourceLayout::Raw16,
        params: &params,
        geometry,
        display: spec.display(),
        stages: IspStageSet::ALL.without(isp_vulkan::viewfinder::IspStage::AwbStatistics),
    };
    record_and_submit(
        &context,
        &mut fused_isp,
        &fused_req,
        &gpu_source.source(),
        0,
        BackdropFrameNumber(1),
    );
    let fused_run = readback(&mut fused_isp, 0);
    assert_eq!(split_run.pixels, fused_run.pixels, "выход должен совпасть бит в бит");

    drop((gpu_source, front, split_isp, fused_isp));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

#[test]
fn awb_statistics_match_fused_and_cpu_across_single_tile_general_saturated_and_negative() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();

    // Кадр 256×192 (128×96 ячеек) с сеткой 4×3: на полном кадре каждая плитка = 32×32 ячеек,
    // и группа 32×4 целиком лежит в одной плитке (`SingleTilePerGroup`); на кропе 200×144 (100×72 ячеек)
    // границы плиток режут группы → `General`.
    let full_size = PixelSize::new(256, 192);
    let full_rect = PixelRect {
        left: 0,
        top: 0,
        size: full_size,
    };
    let zoom_crop = PixelRect {
        left: 28,
        top: 24,
        size: PixelSize::new(200, 144),
    };
    let mut isp_config = test_config(ViewfinderStorageFormat::PreferTenBitUnorm);
    isp_config.awb_statistics = AwbStatisticsSettings {
        grid: TileGrid { columns: 4, rows: 3 },
        ..AwbStatisticsSettings::default()
    };
    isp_config.largest_mosaic = isp_vulkan::viewfinder::LargestMosaicConfig {
        width: 256,
        height: 192,
    };

    let spec = ParamsSpec {
        black: [64.0; 4],
        white: 1088.0,
        pattern: BayerPattern::GRBG,
        // `reference_upright` (`isp_model::run_reference`) поддерживает прежнюю основу; AWB не зависит от основы тона.
        tone_base: ToneBase::Legacy,
        ..ParamsSpec::default()
    };
    let params = with_map(&spec.build(), &asymmetric_map(17, 13));
    let raw = RawFrame::from_fn(256, 192, spec.pattern, |x, y, c| {
        let hash = (x * 7919 + y * 104_729 + c as u32 * 31) % 1000;
        if x < 64 {
            // Отрицательные отсчёты ниже чёрного 64 (доля AWB обязана обрезать < 0 в 0, но не путаться с пересветом).
            (hash % 64) as u16
        } else if x >= 192 && y >= 120 && hash.is_multiple_of(5) {
            // Пересвет >= порога насыщения AWB (`1085` → ~0.997).
            1085
        } else {
            64 + ((hash as f32 / 1000.0) * 900.0).round() as u16
        }
    });
    let gpu_source = GpuSource::new(&context, &raw, SourceLayout::Raw16);
    let mut front = ViewfinderFrontPass::new(&context, &front_config_matching(&isp_config)).unwrap();
    let mut split_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();
    let mut fused_isp = ViewfinderIsp::new(&context, &isp_config).unwrap();

    for (label, crop, expected_layout) in [
        ("full_single_tile", full_rect, AwbGroupLayout::SingleTilePerGroup),
        ("zoom_general", zoom_crop, AwbGroupLayout::General),
    ] {
        let shape = isp_vulkan::viewfinder::front_pass::awb_layout::FrontPassAwbShape {
            valid_cells: (full_rect.size.width / 2, full_rect.size.height / 2),
            crop_offset_cells: ((crop.left - full_rect.left) / 2, (crop.top - full_rect.top) / 2),
            crop_cells: (crop.size.width / 2, crop.size.height / 2),
            group: (32, 4),
            grid: isp_config.awb_statistics.grid,
        };
        assert_eq!(shape.group_layout(), expected_layout, "{label}");

        let geometry = ViewfinderGeometry {
            valid_area: full_rect,
            crop,
            sensor_orientation: SensorOrientation::Degrees0,
            allocation: OutputAllocation::Exact,
        };
        let (_, front_awb) = run_split_frame(
            &context,
            &mut front,
            &mut split_isp,
            &gpu_source.source(),
            &params,
            spec.display(),
            geometry,
            FrontPassAwbMode::Compute,
            StreamGeneration(1),
            1,
        );
        let front_awb = front_awb.expect("AWB статистика переднего прохода");
        let reference = reference_upright_in_valid_area(
            &raw,
            full_rect,
            crop,
            SensorOrientation::Degrees0,
            &params,
        );
        let cpu_awb = cpu_awb_statistics(&reference.run, &isp_config.awb_statistics);
        assert!(
            front_awb.tiles().iter().map(|t| t.saturated_cells).sum::<u32>() > 0,
            "{label}: тест обязан проверять и пересвеченные ячейки"
        );

        let fused_req = RunRequest {
            raw: &raw,
            layout: SourceLayout::Raw16,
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
            BackdropFrameNumber(1),
        );
        let fused_run = readback(&mut fused_isp, 0);

        assert_eq!(front_awb, cpu_awb, "{label}: передний проход vs CPU");
        assert_eq!(
            Some(&front_awb),
            fused_run.report.awb_statistics.as_ref(),
            "{label}: передний проход vs слитый"
        );
    }

    drop((gpu_source, front, split_isp, fused_isp));
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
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
    assert_eq!(isp.variant_stats().evicted, 0, "не должно быть вытеснений после прогрева обоих семейств");

    // 1. Все 4 основы тона × AWB Compute/Skip на CleanedMosaic.
    for (_, base) in all_tone_bases() {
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
    assert_eq!(front.retired_planes_count(), 0, "collect(0) уже освободил старую плоскость");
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
