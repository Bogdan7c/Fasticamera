//! Числа сводки уровней переднего прохода (flight-recorder 01a, стадия `front_levels`) против независимого эталона на
//! CPU: эталон считает поля по СЦЕНЕ (коды сенсора, уровни, усиления баланса белого из `IspParams`) и карте зон
//! собранной сводки, а не по прочитанной картинке.
//!
//! * 1:1 — все пять полей по каждой зоне ТОЧНО (деление шейдера — `divide_correctly_rounded`, умножения `precise`);
//! * area-box — `sensor_clipped_cells` и `below_black_cells` точно, остальное — в пределах допуска округления
//!   (деление среднего бокса в шейдере обычное, до 2,5 ULP по спецификации Vulkan);
//! * сетки 4×4 и 16×16 (с группой 4×4 ячейки — настоящие 16 колонок) дают одни и те же суммы.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod front_summary_support;
mod viewfinder_support;

use front_summary_support::{FrontRig, RectangleScene, SENSOR_H, SENSOR_W, collected_map};
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryZoneMap};
use isp_model::cfa::BayerPattern;
use isp_model::params::IspParams;
use isp_model::tone::base::WhitePolicy;
use isp_vulkan::viewfinder::front_pass::FrontPreviewPacking;
use isp_vulkan::viewfinder::front_pass::summary::FrontSummary;
use isp_vulkan::viewfinder::{FrontPassAwbMode, PreviewResolutionPolicy, PreviewSamplingMode};
use viewfinder_support::{ParamsSpec, SourceLayout, assert_no_validation_errors, gpu_context_or_skip};

/// Поля сводки по номерам (зеркало `front_levels_summary.glsl`).
const SENSOR_CLIPPED: usize = 0;
const BELOW_BLACK: usize = 1;
const WB_CLIPPED: usize = 2;
const LEVEL: usize = 3;
const SHADING: usize = 4;
const FIELDS: usize = 5;

/// Группа 4×4 ячейки: 16 нитей (≥ 5 полей), на 64×48 ячеек даёт 16×12 групп — настоящие 16 колонок зон.
const SMALL_WORKGROUP: (u32, u32) = (4, 4);

fn scene_params() -> IspParams {
    let params = ParamsSpec {
        pattern: BayerPattern::RGGB,
        ..ParamsSpec::default()
    }
    .build();
    assert_eq!(
        params.white_policy,
        WhitePolicy::SensorLevel,
        "эталон считает потолок баланса белого равным 1,0"
    );
    params
}

/// Что видит эталон в одной ячейке выхода до подсчёта полей.
struct CellObservation {
    /// Наибольший сырой код по позициям (у area-box — по всему боксу источника).
    raw_peak: [u32; 4],
    /// Знаковое нормированное значение по позициям, до виньетирования.
    signed_linear: [f32; 4],
}

/// Читает ячейку 1:1: коды сцены в позициях (0,0), (1,0), (0,1), (1,1) ячейки источника `source_cell`.
fn native_observation(scene: &RectangleScene, params: &IspParams, source_cell: (u32, u32)) -> CellObservation {
    let (black, white) = (params.levels.black_pattern(), params.levels.white());
    let mut raw_peak = [0_u32; 4];
    let mut signed_linear = [0.0_f32; 4];
    for (position, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
        let code = u32::from(scene.code(source_cell.0 * 2 + dx, source_cell.1 * 2 + dy));
        raw_peak[position] = code;
        signed_linear[position] = (code as f32 - black[position]) / (white - black[position]);
    }
    CellObservation {
        raw_peak,
        signed_linear,
    }
}

/// Читает ячейку area-box: те же циклы и порядок операций `f32`, что в шейдере (`viewfinder_front_awb_main.glsl`).
fn area_observation(
    scene: &RectangleScene,
    params: &IspParams,
    packing: &FrontPreviewPacking,
    crop_cells: (u32, u32),
    cell: (u32, u32),
) -> CellObservation {
    let (black, white) = (params.levels.black_pattern(), params.levels.white());
    let (scale_x, scale_y) = packing.scale;
    let axis = |index: u32, scale: f32, size: u32| -> (u32, u32, f32, f32) {
        let start_f = index as f32 * scale;
        let end_f = (index + 1) as f32 * scale;
        let start = (start_f.floor() as u32).min(size - 1);
        let end = (end_f.ceil() as u32).max(start + 1).min(size);
        (start, end, start_f, end_f)
    };
    let (ix_start, ix_end, x0f, x1f) = axis(cell.0, scale_x, crop_cells.0);
    let (iy_start, iy_end, y0f, y1f) = axis(cell.1, scale_y, crop_cells.1);
    let mut sum_raw = [0.0_f32; 4];
    let mut sum_w = 0.0_f32;
    let mut raw_peak = [0_u32; 4];
    for iy in iy_start..iy_end {
        let wy = ((iy + 1) as f32).min(y1f) - (iy as f32).max(y0f);
        if wy <= 0.0 {
            continue;
        }
        let mut row_raw = [0.0_f32; 4];
        let mut row_w = 0.0_f32;
        for ix in ix_start..ix_end {
            let wx = ((ix + 1) as f32).min(x1f) - (ix as f32).max(x0f);
            if wx <= 0.0 {
                continue;
            }
            let observed = native_observation(scene, params, (ix, iy));
            for position in 0..4 {
                row_raw[position] += wx * observed.raw_peak[position] as f32;
                raw_peak[position] = raw_peak[position].max(observed.raw_peak[position]);
            }
            row_w += wx;
        }
        for position in 0..4 {
            sum_raw[position] += wy * row_raw[position];
        }
        sum_w += wy * row_w;
    }
    let mut signed_linear = [0.0_f32; 4];
    if sum_w > 0.0 {
        for position in 0..4 {
            signed_linear[position] = (sum_raw[position] / sum_w - black[position]) / (white - black[position]);
        }
    }
    CellObservation {
        raw_peak,
        signed_linear,
    }
}

/// Пять полей одной ячейки по её наблюдению (определения — в шапке `front_levels_summary.glsl`).
fn fields_of_cell(observation: &CellObservation, params: &IspParams, cell_channels: [usize; 4]) -> [u64; FIELDS] {
    let white = params.levels.white();
    let wb = params.white_balance.as_array();
    let sensor_clipped = observation.raw_peak.iter().any(|&code| code as f32 >= white);
    let below_black = observation.signed_linear.iter().any(|&value| value < 0.0);
    let mut wb_clipped = false;
    let mut balanced_sum = 0.0_f32;
    for position in 0..4 {
        let product = observation.signed_linear[position] * wb[cell_channels[position]];
        wb_clipped |= product > 1.0;
        balanced_sum += product.min(1.0);
    }
    let level = (balanced_sum * 0.25).clamp(0.0, 1.0);
    [
        u64::from(sensor_clipped),
        u64::from(below_black),
        u64::from(wb_clipped),
        (level * 1023.0 + 0.5).floor() as u64,
        // Карты виньетирования нет: усиление 1 на каждой позиции.
        256,
    ]
}

/// Эталон по каждой зоне карты: суммы пяти полей по ячейкам прямоугольника зоны.
fn reference_zones(
    map: &SummaryZoneMap,
    params: &IspParams,
    observe: &dyn Fn((u32, u32)) -> CellObservation,
) -> Vec<[u64; FIELDS]> {
    // Каналы CFA по позициям ячейки (0 R, 1 G, 2 B): у RGGB — R, G / G, B.
    let channels = [0, 1, 1, 2];
    let mut zones = Vec::new();
    for row in 0..map.rows() {
        for column in 0..map.columns() {
            let rect = map.zone_rect(column, row).unwrap();
            let mut sums = [0_u64; FIELDS];
            for y in rect.y0..rect.y1 {
                for x in rect.x0..rect.x1 {
                    let fields = fields_of_cell(&observe((x, y)), params, channels);
                    for (sum, value) in sums.iter_mut().zip(fields) {
                        *sum += value;
                    }
                }
            }
            zones.push(sums);
        }
    }
    zones
}

fn gpu_zones(rig: &FrontRig, map: &SummaryZoneMap) -> Vec<[u64; FIELDS]> {
    (0..map.zone_count())
        .map(|zone| {
            let fields = rig.zone_fields(zone);
            assert_eq!(fields.len(), FIELDS);
            std::array::from_fn(|index| fields[index])
        })
        .collect()
}

#[test]
fn native_summary_fields_equal_the_cpu_reference_in_every_zone_for_grids_4x4_and_16x16() {
    let Some(context) = gpu_context_or_skip() else { return };
    let scene = RectangleScene::standard();
    let params = scene_params();
    let raw = scene.raw_frame(BayerPattern::RGGB);
    let mut rig = FrontRig::new(
        &context,
        &raw,
        SourceLayout::Raw10 { padding_bytes: 0 },
        params.clone(),
        PreviewResolutionPolicy::FullSensor,
        SMALL_WORKGROUP,
    );
    rig.front.ensure_levels_summary().unwrap();
    assert!(matches!(rig.plan.sampling, PreviewSamplingMode::Native1x1));
    let mut totals = Vec::new();
    for requested in [SummaryGrid::new(4, 4).unwrap(), SummaryGrid::new(16, 16).unwrap()] {
        let run = rig.run(FrontSummary::Collect(requested), FrontPassAwbMode::Skip);
        let map = collected_map(&run);
        assert_eq!(
            map.columns(),
            requested.columns(),
            "группа 4×4 ячейки даёт настоящие колонки зон"
        );
        let expected = reference_zones(&map, &params, &|cell| native_observation(&scene, &params, cell));
        let actual = gpu_zones(&rig, &map);
        for (zone, (got, want)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(
                got, want,
                "зона {zone} сетки {requested:?}: поля {FIELDS} по порядку шейдера"
            );
        }
        totals.push(
            (0..FIELDS)
                .map(|field| rig.readout.field_total(field).unwrap())
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(totals[0], totals[1], "суммы не зависят от сетки зон");
    // Сцена не вырождена: каждое поле, кроме усиления, ненулевое, а зоны различаются между собой.
    assert!(totals[0][..4].iter().all(|&total| total > 0), "{:?}", totals[0]);
    assert_no_validation_errors(&context);
}

#[test]
fn sensor_clipped_and_below_black_cells_appear_only_in_zones_the_rectangles_touch() {
    let Some(context) = gpu_context_or_skip() else { return };
    let scene = RectangleScene::standard();
    let params = scene_params();
    let raw = scene.raw_frame(BayerPattern::RGGB);
    let mut rig = FrontRig::new(
        &context,
        &raw,
        SourceLayout::Raw16,
        params,
        PreviewResolutionPolicy::FullSensor,
        SMALL_WORKGROUP,
    );
    rig.front.ensure_levels_summary().unwrap();
    let run = rig.run(
        FrontSummary::Collect(SummaryGrid::new(16, 16).unwrap()),
        FrontPassAwbMode::Skip,
    );
    let map = collected_map(&run);
    // Прямоугольники сцены в ячейках выхода (1:1: пиксели / 2).
    let touches = |rect: gpu_vulkan::shader_summary::UnitRect, (x0, x1, y0, y1): (u32, u32, u32, u32)| {
        rect.x0 < x1 / 2 && rect.x1 > x0 / 2 && rect.y0 < y1 / 2 && rect.y1 > y0 / 2
    };
    for row in 0..map.rows() {
        for column in 0..map.columns() {
            let rect = map.zone_rect(column, row).unwrap();
            let fields = rig.zone_fields(map.zone_index(column, row).unwrap());
            assert_eq!(
                fields[SENSOR_CLIPPED] > 0,
                touches(rect, scene.saturated),
                "зона ({column},{row}) {rect:?}: пересвет сенсора ровно там, где насыщенный прямоугольник"
            );
            assert_eq!(
                fields[BELOW_BLACK] > 0,
                touches(rect, scene.dark),
                "зона ({column},{row}) {rect:?}: ниже чёрного ровно там, где тёмный прямоугольник"
            );
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn area_box_summary_counts_sensor_clipping_and_below_black_exactly_and_levels_within_rounding() {
    let Some(context) = gpu_context_or_skip() else { return };
    let scene = RectangleScene::standard();
    let params = scene_params();
    let raw = scene.raw_frame(BayerPattern::RGGB);
    let mut rig = FrontRig::new(
        &context,
        &raw,
        SourceLayout::Raw16,
        params.clone(),
        PreviewResolutionPolicy::ScreenSize {
            display_logical: ash::vk::Extent2D { width: 45, height: 100 },
        },
        SMALL_WORKGROUP,
    );
    rig.front.ensure_levels_summary().unwrap();
    assert!(matches!(rig.plan.sampling, PreviewSamplingMode::AreaBox { .. }));
    let packing = FrontPreviewPacking::from_plan(&rig.plan, front_summary_support::valid_area());
    let crop_cells = (SENSOR_W / 2, SENSOR_H / 2);
    let mut totals = Vec::new();
    for requested in [SummaryGrid::new(4, 4).unwrap(), SummaryGrid::new(16, 16).unwrap()] {
        let run = rig.run(FrontSummary::Collect(requested), FrontPassAwbMode::Skip);
        let map = collected_map(&run);
        let expected = reference_zones(&map, &params, &|cell| {
            area_observation(&scene, &params, &packing, crop_cells, cell)
        });
        let actual = gpu_zones(&rig, &map);
        for (zone, (got, want)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(got[SENSOR_CLIPPED], want[SENSOR_CLIPPED], "зона {zone}: пересвет бокса");
            assert_eq!(got[BELOW_BLACK], want[BELOW_BLACK], "зона {zone}: ниже чёрного");
            let cells = map.zone_units(zone).unwrap();
            // Допуск яркости и баланса белого — не более одного кода и одной ячейки на ячейку зоны.
            assert!(
                got[LEVEL].abs_diff(want[LEVEL]) <= cells,
                "зона {zone}: яркость {got:?} против {want:?}"
            );
            assert!(
                got[WB_CLIPPED].abs_diff(want[WB_CLIPPED]) <= cells / 8 + 1,
                "зона {zone}: потолок WB"
            );
            assert_eq!(got[SHADING], 256 * cells, "зона {zone}: без карты усиление 1");
        }
        totals.push(
            (0..FIELDS)
                .map(|field| rig.readout.field_total(field).unwrap())
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(totals[0], totals[1], "суммы area-box не зависят от сетки зон");
    assert!(totals[0][SENSOR_CLIPPED] > 0 && totals[0][BELOW_BLACK] > 0);
    assert_no_validation_errors(&context);
}

/// Цена сборки близнецов переднего прохода (12 пайплайнов) на ПК: «холодно» — первый проход устройства, «тёпло» —
/// второй на том же устройстве. Числа печатаются для отчёта (`--nocapture`).
#[test]
fn building_the_front_pass_twins_cost_is_measured_cold_and_warm() {
    let Some(context) = gpu_context_or_skip() else { return };
    let scene = RectangleScene::standard();
    let raw = scene.raw_frame(BayerPattern::RGGB);
    let mut build_ms = Vec::new();
    for _ in 0..2 {
        let mut rig = FrontRig::new(
            &context,
            &raw,
            SourceLayout::Raw10 { padding_bytes: 0 },
            scene_params(),
            PreviewResolutionPolicy::FullSensor,
            SMALL_WORKGROUP,
        );
        assert!(!rig.front.has_levels_summary());
        let started = std::time::Instant::now();
        rig.front.ensure_levels_summary().unwrap();
        build_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        assert!(rig.front.has_levels_summary(), "близнецы построены");
    }
    println!(
        "front pass levels twins build: cold {:.1} ms, warm {:.1} ms",
        build_ms[0], build_ms[1]
    );
    assert_no_validation_errors(&context);
}
