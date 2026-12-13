//! Положение сетки статистики: 4:3 и 16:9 основной камеры, зум, и главное — что тап в нужной точке
//! сцены даёт вес именно тем плиткам, под которыми эта точка лежит.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "в тестах падение — сигнал провала"
)]

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::fixtures::camera_id;
use camera_contract::geometry::SensorOrientation;
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, TargetFrameRate};
use camera_contract::three_a::{MeteringRegion, SensorPoint};
use isp_model::statistics::TileGrid;
use scene_estimation::exposure::{MeteringArea, MeteringConfig, MeteringWeights};

use super::*;

const BUFFER: PixelSize = PixelSize::new(4096, 3072);
const GRID: TileGrid = TileGrid { columns: 32, rows: 24 };

fn passport(readout: ReadoutAspect, valid_height: u32) -> StreamPassport {
    StreamPassport {
        camera: camera_id("0"),
        raw_format: RawFormat::Raw16,
        buffer_size: BUFFER,
        readout,
        valid_area: PixelRect {
            left: 0,
            top: 0,
            size: PixelSize::new(BUFFER.width, valid_height),
        },
        sensor_area: camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(BUFFER),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Rggb,
        },
        static_levels: SensorLevels {
            black_level_pattern: [64; 4],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(30).unwrap(),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    }
}

fn full_crop(valid_height: u32) -> PixelRect {
    PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(BUFFER.width, valid_height),
    }
}

fn spot(x: f32, y: f32) -> MeteringArea {
    MeteringArea::Spot(MeteringRegion::new(SensorPoint::new(x, y).unwrap(), 0.01).unwrap())
}

/// Индекс плитки с наибольшим весом.
fn heaviest_tile(weights: &MeteringWeights) -> (u32, u32) {
    let (index, _) = weights
        .weights()
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.total_cmp(right.1))
        .unwrap();
    let index = u32::try_from(index).unwrap();
    (index % GRID.columns, index / GRID.columns)
}

#[test]
fn four_by_three_grid_covers_the_whole_active_area() {
    let placement = tile_placement(
        &passport(ReadoutAspect::FourByThree, 3072),
        StatisticsCoverage::whole_grid_visible(full_crop(3072)),
    )
    .unwrap();
    let expected = TilePlacement::new(0.0, 0.0, 1.0, 1.0, 4096.0 / 3072.0).unwrap();
    assert_eq!(placement, expected);
}

#[test]
fn sixteen_by_nine_grid_is_the_central_band_of_the_active_area() {
    // Строки 0–2303 буфера = строки 384–2687 активной области = доли 0,125…0,875.
    let placement = tile_placement(
        &passport(ReadoutAspect::SixteenByNine, 2304),
        StatisticsCoverage::whole_grid_visible(full_crop(2304)),
    )
    .unwrap();
    let expected = TilePlacement::new(0.0, 0.125, 1.0, 0.875, 4096.0 / 3072.0).unwrap();
    assert_eq!(placement, expected);
}

#[test]
fn a_tap_lands_on_the_tile_under_it_in_both_readout_modes() {
    let config = MeteringConfig::default();
    // 4:3: центр плитки (столбец 8, строка 12) лежит в (8,5/32; 12,5/24) активной области.
    let four = tile_placement(
        &passport(ReadoutAspect::FourByThree, 3072),
        StatisticsCoverage::whole_grid_visible(full_crop(3072)),
    )
    .unwrap();
    let weights = MeteringWeights::build(GRID, four, spot(8.5 / 32.0, 12.5 / 24.0), &config).unwrap();
    assert_eq!(heaviest_tile(&weights), (8, 12));
    // 16:9: центр строки 4 сетки лежит на 0,125 + 0,75 · 4,5/24 = 0,265625 высоты активной области.
    // Без перевода осей (по высоте буфера) та же точка попала бы в строку 6.
    let sixteen = tile_placement(
        &passport(ReadoutAspect::SixteenByNine, 2304),
        StatisticsCoverage::whole_grid_visible(full_crop(2304)),
    )
    .unwrap();
    let weights = MeteringWeights::build(GRID, sixteen, spot(8.5 / 32.0, 0.265_625), &config).unwrap();
    assert_eq!(heaviest_tile(&weights), (8, 4));
}

#[test]
fn a_tap_outside_the_sixteen_by_nine_band_is_reported_not_guessed() {
    // Верхние 12 % активной области в режиме 16:9 сенсор не читает: регион туда не попадает в сетку.
    let placement = tile_placement(
        &passport(ReadoutAspect::SixteenByNine, 2304),
        StatisticsCoverage::whole_grid_visible(full_crop(2304)),
    )
    .unwrap();
    let region = MeteringRegion::new(SensorPoint::new(0.5, 0.02).unwrap(), 0.02).unwrap();
    let result = MeteringWeights::build(GRID, placement, MeteringArea::Spot(region), &MeteringConfig::default());
    assert_eq!(result, Err(MeteringWeightsError::RegionOutsideGrid));
}

#[test]
fn a_zoomed_crop_shifts_the_grid_so_the_tap_still_hits_the_right_scene_point() {
    // Зум 2×: кадрирование — центральная четверть буфера. Точка (0,5; 0,5) — центр, плитка в середине сетки.
    let crop = PixelRect {
        left: 1024,
        top: 768,
        size: PixelSize::new(2048, 1536),
    };
    let placement = tile_placement(
        &passport(ReadoutAspect::FourByThree, 3072),
        StatisticsCoverage::whole_grid_visible(crop),
    )
    .unwrap();
    let expected = TilePlacement::new(0.25, 0.25, 0.75, 0.75, 4096.0 / 3072.0).unwrap();
    assert_eq!(placement, expected);
    // Центр плитки (столбец 8, строка 12) кадрирования: x = 0,25 + 0,5 · 8,5/32, y = 0,25 + 0,5 · 12,5/24.
    let (x, y) = (0.25 + 0.5 * 8.5 / 32.0, 0.25 + 0.5 * 12.5 / 24.0);
    let weights = MeteringWeights::build(GRID, placement, spot(x, y), &MeteringConfig::default()).unwrap();
    assert_eq!(heaviest_tile(&weights), (8, 12));
}

#[test]
fn degenerate_buffer_is_an_error() {
    let mut broken = passport(ReadoutAspect::FourByThree, 3072);
    broken.buffer_size = PixelSize::new(0, 0);
    assert_eq!(
        tile_placement(&broken, StatisticsCoverage::whole_grid_visible(full_crop(3072))),
        Err(MeteringWeightsError::InvalidPlacement)
    );
}

#[test]
fn a_video_grid_wider_than_the_visible_window_meters_only_the_window() {
    // Видео при зуме 2×: сетка покрывает поле плана (вся полоса буфера), а в файле — центральная четверть.
    let stream = passport(ReadoutAspect::FourByThree, 3072);
    let grid = full_crop(3072);
    let window = PixelRect {
        left: 1024,
        top: 768,
        size: PixelSize::new(2048, 1536),
    };
    let placement = tile_placement(&stream, StatisticsCoverage::grid_with_visible_window(grid, window)).unwrap();
    let weights = MeteringWeights::build(GRID, placement, MeteringArea::Matrix, &MeteringConfig::default()).unwrap();
    let outside: f32 = (0..GRID.rows)
        .flat_map(|row| (0..GRID.columns).map(move |column| (column, row)))
        .filter(|&(column, row)| !(8..24).contains(&column) || !(6..18).contains(&row))
        .map(|(column, row)| weights.weights()[(row * GRID.columns + column) as usize])
        .sum();
    assert_eq!(outside, 0.0, "плитки вне окна зума не участвуют в замере");
    assert!(
        (weights.weights().iter().sum::<f32>() - 1.0).abs() < 1e-5,
        "веса окна нормированы"
    );
}

// ---- размер изображения ячеек, над которым считаются плитки (журнал: `ae_tiles.extent`) ----

fn screen_size_plan(display: (u32, u32)) -> PreviewGridPlan {
    use isp_vulkan::viewfinder::PreviewResolutionPolicy;
    PreviewGridPlan::resolve(
        PixelRect {
            left: 0,
            top: 0,
            size: BUFFER,
        },
        &camera_contract::viewfinder_crop::ViewfinderCrop::FULL_SENSOR,
        SensorOrientation::Degrees0,
        PreviewResolutionPolicy::ScreenSize {
            display_logical: ash::vk::Extent2D {
                width: display.0,
                height: display.1,
            },
        },
    )
    .unwrap()
}

#[test]
fn without_a_grid_plan_the_tiles_are_counted_over_the_cells_of_what_is_visible() {
    let shown = PixelRect {
        left: 10,
        top: 4,
        size: PixelSize::new(2000, 1124),
    };
    let coverage = StatisticsCoverage::of_frame(None, shown);
    assert_eq!(coverage.cell_extent, PixelSize::new(1000, 562));
    let window = StatisticsCoverage::grid_with_visible_window(shown, full_crop(1124));
    assert_eq!(
        window.cell_extent,
        PixelSize::new(1000, 562),
        "ячейки поля сетки, а не окна"
    );
}

#[test]
fn a_downscaled_area_box_plan_counts_the_tiles_over_its_output_cells_not_over_the_field_it_reads() {
    let plan = screen_size_plan((540, 720));
    assert!(
        matches!(
            plan.sampling,
            isp_vulkan::viewfinder::PreviewSamplingMode::AreaBox { .. }
        ),
        "экран в разы меньше сенсора: план с уменьшением"
    );
    let shown = full_crop(3072);
    let coverage = StatisticsCoverage::of_frame(Some(&plan), shown);
    assert_eq!(
        coverage.cell_extent,
        PixelSize::new(plan.output_cells.width, plan.output_cells.height),
        "делитель плитки — размер выхода плана"
    );
    assert!(
        coverage.cell_extent.width < plan.source_crop.size.width / 2,
        "и он меньше поля плана в ячейках: {:?} против {:?}",
        coverage.cell_extent,
        plan.source_crop.size
    );
    assert_eq!(
        coverage.grid, plan.source_crop,
        "положение сетки по-прежнему — поле плана"
    );
}

#[test]
fn a_native_one_to_one_plan_reads_exactly_its_field_so_the_shader_divisor_equals_the_output_cells() {
    // Передний проход без area-box делит на кроп поля плана в ячейках, а журнал называет размер выхода плана: они
    // обязаны совпасть у каждого плана 1:1, иначе зоны `ae_tiles` поехали бы относительно плиток шейдера.
    use camera_contract::viewfinder_crop::{CropAspect, CropCenter, ViewfinderCrop, ZoomFactor};
    use isp_vulkan::viewfinder::{PreviewResolutionPolicy, PreviewSamplingMode};
    let valid = PixelRect {
        left: 0,
        top: 0,
        size: BUFFER,
    };
    let zoomed = |ratio: f32| ViewfinderCrop {
        aspect: CropAspect::LongToShort { long: 16, short: 9 },
        zoom: ZoomFactor::new(ratio).unwrap(),
        center: CropCenter::ValidAreaCenter,
    };
    let extent = |width, height| ash::vk::Extent2D { width, height };
    let cases = [
        (
            "экран крупнее кропа",
            ViewfinderCrop::FULL_SENSOR,
            PreviewResolutionPolicy::ScreenSize {
                display_logical: extent(6000, 8000),
            },
        ),
        (
            "зум 4× на экран",
            zoomed(4.0),
            PreviewResolutionPolicy::ScreenSize {
                display_logical: extent(1080, 1920),
            },
        ),
        (
            "полное поле",
            ViewfinderCrop::FULL_SENSOR,
            PreviewResolutionPolicy::FullSensor,
        ),
        (
            "кроп под кодер 4K",
            ViewfinderCrop::FULL_SENSOR,
            PreviewResolutionPolicy::VideoCrop {
                target_extent: extent(3840, 2160),
                stab_margin_cells: extent(64, 36),
            },
        ),
    ];
    let mut native_plans = 0;
    for (name, crop, policy) in cases {
        let plan = PreviewGridPlan::resolve(valid, &crop, SensorOrientation::Degrees0, policy).unwrap();
        let coverage = StatisticsCoverage::of_frame(Some(&plan), plan.source_crop);
        assert_eq!(
            coverage.cell_extent,
            PixelSize::new(plan.output_cells.width, plan.output_cells.height),
            "{name}"
        );
        if plan.sampling == PreviewSamplingMode::Native1x1 {
            native_plans += 1;
            assert_eq!(
                PixelSize::new(plan.output_cells.width * 2, plan.output_cells.height * 2),
                plan.source_crop.size,
                "{name}: план 1:1 читает ровно своё поле"
            );
        } else {
            assert!(
                plan.output_cells.width * 2 <= plan.source_crop.size.width,
                "{name}: area-box не увеличивает: {plan:?}"
            );
        }
    }
    assert!(native_plans >= 2, "в таблице есть и планы 1:1, и с уменьшением");
}
