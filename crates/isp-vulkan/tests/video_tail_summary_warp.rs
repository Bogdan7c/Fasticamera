//! Поля варпа сводки видео-хвоста (flight-recorder, сессия 03, стадия `video_warp` слоя `stabilization`) на реальном GPU
//! (RADV, полная validation): запас до края мозаики, вылет за край и сдвиг выборки относительно «неподвижной камеры».
//!
//! Что доказываем (результат, а не вызов): сетки с ИЗВЕСТНЫМ преобразованием (перенос, поворот, вылет части кадра за
//! край) дают в каждой зоне числа, совпадающие с независимым CPU-эталоном по пикселям выхода (`f64`, формулы из
//! описания полей); «неподвижная» сетка даёт нулевой сдвиг и нулевой `edge_px` (тождественная сетка не даёт ложного
//! края); сводка не меняет картинку; сетка без «неподвижной камеры» честно помечена и сдвига не выдумывает.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod saturation_support;
mod tail_summary_support;
mod video_direct_support;

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryZoneMap};
use isp_vulkan::video::{
    TailSummary, TailSummaryCollect, TailSummaryVariant, VIDEO_WARP_RECORD_SHADER_FIELDS,
    VIDEO_WARP_SUMMARY_FIELD_NAMES, VideoTailColorMode, VideoWarpGrid, WarpStillReference, WarpSummaryState,
};
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip};
use tail_summary_support::{RigRun, TailRig, params_with_exposure};
use video_direct_support::{SENSOR_H, SENSOR_W, synthetic_raw};

/// Поля сводки по номерам шейдера (зеркало `video_tail_summary.glsl`).
const EDGE: usize = 6;
const EDGE_MARGIN_MIN: usize = 7;
const EDGE_OVERRUN_MAX: usize = 8;
const SHIFT_MAX: usize = 9;
const SHIFT_SUM: usize = 10;

/// Допуск «за краем» шейдера, индексы мозаики (зеркало `VIDEO_WARP_EDGE_TOLERANCE` в `video_fused_warp_sample.glsl`).
const EDGE_TOLERANCE_MOSAIC_PX: f64 = 1.0 / 128.0;

/// Выход варп-хвоста стенда (`target_extent(true)`) и размер сенсора в пикселях.
const OUT_W: u32 = 96;
const OUT_H: u32 = 54;
const SENSOR: (f64, f64) = (SENSOR_W as f64, SENSOR_H as f64);

/// Сетка узлов `9×10`: границы ячеек сетки по Y (`54 / 9 = 6` пикселей) и по X (`96 / 8 = 12`) приходятся на чётные
/// пиксели, поэтому блок 2×2 шейдера никогда не лежит в двух ячейках, а билинейное поле считается им точно.
const NODE_COLS: u32 = 9;
const NODE_ROWS: u32 = 10;

/// «Неподвижная камера» теста: окно выхода 96×54 пикселя сенсора 1:1 с левым верхним углом `(32, 33)`.
const STILL_OFFSET_PX: (f64, f64) = (32.0, 33.0);

fn still_reference() -> WarpStillReference {
    WarpStillReference {
        scale: [OUT_W as f32 / SENSOR_W as f32, OUT_H as f32 / SENSOR_H as f32],
        offset: [
            (STILL_OFFSET_PX.0 / SENSOR.0) as f32,
            (STILL_OFFSET_PX.1 / SENSOR.1) as f32,
        ],
    }
}

/// Положение узла «неподвижной камеры» `(ix, iy)` в пикселях сенсора.
fn still_node_px(ix: u32, iy: u32) -> (f64, f64) {
    let u = f64::from(ix) / f64::from(NODE_COLS - 1);
    let v = f64::from(iy) / f64::from(NODE_ROWS - 1);
    (
        STILL_OFFSET_PX.0 + u * f64::from(OUT_W),
        STILL_OFFSET_PX.1 + v * f64::from(OUT_H),
    )
}

/// Сетка из преобразования узлов `transform` (пиксели сенсора → пиксели сенсора) с приложенной «неподвижной камерой».
fn grid_with(transform: impl Fn(u32, u32, (f64, f64)) -> (f64, f64)) -> (VideoWarpGrid, Vec<(f64, f64)>) {
    let mut nodes_px = Vec::new();
    for iy in 0..NODE_ROWS {
        for ix in 0..NODE_COLS {
            nodes_px.push(transform(ix, iy, still_node_px(ix, iy)));
        }
    }
    let nodes_uv = nodes_px
        .iter()
        .map(|&(x, y)| [(x / SENSOR.0) as f32, (y / SENSOR.1) as f32])
        .collect();
    let grid = VideoWarpGrid::new(NODE_COLS, NODE_ROWS, nodes_uv)
        .unwrap()
        .with_still_reference(still_reference());
    (grid, nodes_px)
}

/// Позиция выборки пикселя выхода `(x, y)` в пикселях сенсора: билинейное поле узлов в центре пикселя.
fn sample_px(nodes_px: &[(f64, f64)], x: u32, y: u32) -> (f64, f64) {
    let gu = (f64::from(x) + 0.5) / f64::from(OUT_W) * f64::from(NODE_COLS - 1);
    let gv = (f64::from(y) + 0.5) / f64::from(OUT_H) * f64::from(NODE_ROWS - 1);
    let x0 = (gu.floor() as usize).min(NODE_COLS as usize - 2);
    let y0 = (gv.floor() as usize).min(NODE_ROWS as usize - 2);
    let (fx, fy) = (gu - x0 as f64, gv - y0 as f64);
    let node = |dx: usize, dy: usize| nodes_px[(y0 + dy) * NODE_COLS as usize + x0 + dx];
    let mix = |a: (f64, f64), b: (f64, f64), t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    let top = mix(node(0, 0), node(1, 0), fx);
    let bottom = mix(node(0, 1), node(1, 1), fx);
    mix(top, bottom, fy)
}

/// Положение «неподвижной камеры» для пикселя выхода `(x, y)`, пиксели сенсора.
fn still_px(x: u32, y: u32) -> (f64, f64) {
    (
        STILL_OFFSET_PX.0 + f64::from(x) + 0.5,
        STILL_OFFSET_PX.1 + f64::from(y) + 0.5,
    )
}

/// CPU-эталон одной зоны (по прямоугольнику зоны): `[edge_px, margin_min_q4, overrun_max_q4, shift_max_q4, shift_sum_q4]`.
///
/// Мозаика стенда — весь сенсор 1:1 (`Native`, начало 0): позиция пикселя сенсора `s` лежит в индексе мозаики `s - ½`,
/// допустимый диапазон индексов `[0, size - 1]`, запас — расстояние до ближайшей из четырёх границ.
fn reference_zone(map: &SummaryZoneMap, column: u32, row: u32, nodes_px: &[(f64, f64)]) -> [u64; 5] {
    let rect = map.zone_rect(column, row).unwrap();
    let (mut edge_px, mut margin_min, mut overrun_max, mut shift_max, mut shift_sum) =
        (0_u64, u64::MAX, 0_u64, 0_u64, 0_u64);
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            let (sample_x, sample_y) = sample_px(nodes_px, x, y);
            let (index_x, index_y) = (sample_x - 0.5, sample_y - 0.5);
            let tolerance = EDGE_TOLERANCE_MOSAIC_PX;
            if index_x < -tolerance
                || index_y < -tolerance
                || index_x > SENSOR.0 - 1.0 + tolerance
                || index_y > SENSOR.1 - 1.0 + tolerance
            {
                edge_px += 1;
            }
            let margin = index_x
                .min(SENSOR.0 - 1.0 - index_x)
                .min(index_y)
                .min(SENSOR.1 - 1.0 - index_y);
            let margin_q4 = (margin * 4.0 + 0.5).floor();
            margin_min = margin_min.min(margin_q4.clamp(0.0, 16_383.0) as u64);
            overrun_max = overrun_max.max((-margin_q4).clamp(0.0, 65_535.0) as u64);
            let (still_x, still_y) = still_px(x, y);
            let shift_q4 = ((sample_x - still_x).hypot(sample_y - still_y) * 4.0 + 0.5).floor();
            shift_max = shift_max.max(shift_q4.min(65_535.0) as u64);
            shift_sum += shift_q4.min(1_023.0) as u64;
        }
    }
    [edge_px, margin_min, overrun_max, shift_max, shift_sum]
}

/// Сводка одного кадра сетки `grid`: стенд, прогон с сеткой зон `4×4` и карта зон.
struct WarpRun {
    rig: TailRig,
    run: RigRun,
    map: SummaryZoneMap,
}

impl WarpRun {
    fn new(context: &GpuContext, grid: &VideoWarpGrid) -> Self {
        let params = params_with_exposure(0.0, false);
        let mut rig = TailRig::new(
            context,
            synthetic_raw(context),
            params,
            Some(grid.clone()),
            VideoTailColorMode::DualLut65,
        );
        rig.video.ensure_tail_summary().unwrap();
        let run = rig.run(TailSummary::Collect(SummaryGrid::new(4, 4).unwrap()));
        let Some(TailSummaryCollect::Ready(info)) = run.summary else {
            panic!("сводка обязана быть собрана, а итог {:?}", run.summary);
        };
        assert_eq!(info.variant, TailSummaryVariant::WarpDualLut);
        let map = info.zone_map;
        Self { rig, run, map }
    }

    fn info(&self) -> isp_vulkan::video::TailSummaryInfo {
        match self.run.summary {
            Some(TailSummaryCollect::Ready(info)) => info,
            other => panic!("сводка обязана быть собрана, а итог {other:?}"),
        }
    }

    fn zone(&self, column: u32, row: u32) -> &[u32] {
        self.rig
            .readout
            .zone_fields(self.map.zone_index(column, row).unwrap())
            .unwrap()
    }

    fn zones(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        let (columns, rows) = (self.map.columns(), self.map.rows());
        (0..rows).flat_map(move |row| (0..columns).map(move |column| (column, row)))
    }

    fn zone_pixels(&self, column: u32, row: u32) -> u64 {
        self.map.zone_units(self.map.zone_index(column, row).unwrap()).unwrap()
    }
}

/// Сверка всех зон с CPU-эталоном. Допуски (почему они такие):
/// * `edge_px` — точно (счёт целых пикселей; тесты подобраны так, что ни один пиксель не лежит у самой границы);
/// * запас и вылет, `shift_max` — ±1 четверть пикселя: эталон считает в `f64`, шейдер в `f32`, округление до четверти
///   пикселя может уйти на единицу, когда значение лежит у границы округления;
/// * `shift_sum` — ±(1 четверть на каждый пиксель, чьё округление спорно): берём 1/20 пикселей зоны + 2 — на порядки
///   больше реальной ошибки `f32` (порядка 1e-4 четверти на пиксель), но много меньше самих сумм.
fn assert_zones_match_the_reference(case: &WarpRun, nodes_px: &[(f64, f64)]) {
    for (column, row) in case.zones() {
        let expected = reference_zone(&case.map, column, row, nodes_px);
        let fields = case.zone(column, row);
        let label = format!("зона {column},{row}");
        assert_eq!(u64::from(fields[EDGE]), expected[0], "{label}: edge_px");
        assert!(
            u64::from(fields[EDGE_MARGIN_MIN]).abs_diff(expected[1]) <= 1,
            "{label}: edge_margin_q4_min {} против {}",
            fields[EDGE_MARGIN_MIN],
            expected[1]
        );
        assert!(
            u64::from(fields[EDGE_OVERRUN_MAX]).abs_diff(expected[2]) <= 1,
            "{label}: edge_overrun_q4_max {} против {}",
            fields[EDGE_OVERRUN_MAX],
            expected[2]
        );
        assert!(
            u64::from(fields[SHIFT_MAX]).abs_diff(expected[3]) <= 1,
            "{label}: still_shift_q4_max {} против {}",
            fields[SHIFT_MAX],
            expected[3]
        );
        let tolerance = case.zone_pixels(column, row) / 20 + 2;
        assert!(
            u64::from(fields[SHIFT_SUM]).abs_diff(expected[4]) <= tolerance,
            "{label}: still_shift_q4_sum {} против {} (допуск {tolerance})",
            fields[SHIFT_SUM],
            expected[4]
        );
    }
}

#[test]
fn a_pure_translation_gives_the_same_exact_shift_in_every_zone() {
    let Some(context) = gpu_context_or_skip() else { return };
    // Сдвиг на (6, -3) пикселя: длина 6,708 пикселя = 26,83 четверти → 27 в КАЖДОМ пикселе, значит, в каждой зоне
    // `still_shift_q4_max == 27`, а сумма = 27 × число пикселей зоны.
    let (grid, nodes_px) = grid_with(|_, _, (x, y)| (x + 6.0, y - 3.0));
    let case = WarpRun::new(&context, &grid);
    assert_eq!(case.info().warp, WarpSummaryState::Complete);
    for (column, row) in case.zones() {
        let fields = case.zone(column, row);
        assert_eq!(fields[SHIFT_MAX], 27, "зона {column},{row}: наибольший сдвиг");
        assert_eq!(
            u64::from(fields[SHIFT_SUM]),
            27 * case.zone_pixels(column, row),
            "зона {column},{row}: сумма сдвигов"
        );
        assert_eq!(fields[EDGE], 0, "зона {column},{row}: края нет");
        assert!(
            fields[EDGE_MARGIN_MIN] > 0 && fields[EDGE_OVERRUN_MAX] == 0,
            "зона {column},{row}: запас положителен"
        );
    }
    assert_zones_match_the_reference(&case, &nodes_px);
    assert_no_validation_errors(&context);
}

#[test]
fn a_rotation_gives_a_shift_that_grows_with_the_distance_from_the_window_centre() {
    let Some(context) = gpu_context_or_skip() else { return };
    // Поворот на 4° вокруг центра окна: сдвиг пикселя = 2·sin(θ/2)·r, где r — расстояние от центра окна выхода.
    let centre = (
        STILL_OFFSET_PX.0 + f64::from(OUT_W) / 2.0,
        STILL_OFFSET_PX.1 + f64::from(OUT_H) / 2.0,
    );
    let angle = 4.0_f64.to_radians();
    let (grid, nodes_px) = grid_with(|_, _, (x, y)| {
        let (dx, dy) = (x - centre.0, y - centre.1);
        (
            centre.0 + dx * angle.cos() - dy * angle.sin(),
            centre.1 + dx * angle.sin() + dy * angle.cos(),
        )
    });
    let case = WarpRun::new(&context, &grid);
    assert_zones_match_the_reference(&case, &nodes_px);
    // Независимая проверка смысла: наибольший сдвиг кадра — у угла окна (r = |(47.5, 26.5)|), а не где-то ещё.
    let corner_radius = (f64::from(OUT_W) / 2.0 - 0.5).hypot(f64::from(OUT_H) / 2.0 - 0.5);
    let expected_corner_q4 = (2.0 * (angle / 2.0).sin() * corner_radius * 4.0).round();
    let overall_max = case.zones().map(|(c, r)| case.zone(c, r)[SHIFT_MAX]).max().unwrap();
    assert!(
        (f64::from(overall_max) - expected_corner_q4).abs() <= 1.0,
        "наибольший сдвиг {overall_max} против формулы {expected_corner_q4} четвертей пикселя"
    );
    let first_zone = case.zone(0, 0)[SHIFT_MAX];
    let centre_ish = case.zone(1, 1)[SHIFT_MAX];
    assert!(
        first_zone > centre_ish,
        "зона у угла ({first_zone}) сдвинута сильнее, чем зона ближе к центру ({centre_ish})"
    );
    // Средний сдвиг по кадру (сумма / (4 · пиксели)) = среднее по формуле поворота.
    let pixels: u64 = case.zones().map(|(c, r)| case.zone_pixels(c, r)).sum();
    let total: u64 = case.zones().map(|(c, r)| u64::from(case.zone(c, r)[SHIFT_SUM])).sum();
    let mean_px = total as f64 / (4.0 * pixels as f64);
    let mut expected_mean = 0.0;
    for y in 0..OUT_H {
        for x in 0..OUT_W {
            let radius =
                (f64::from(x) + 0.5 - f64::from(OUT_W) / 2.0).hypot(f64::from(y) + 0.5 - f64::from(OUT_H) / 2.0);
            expected_mean += 2.0 * (angle / 2.0).sin() * radius;
        }
    }
    expected_mean /= f64::from(OUT_W * OUT_H);
    assert!(
        (mean_px - expected_mean).abs() < 0.05,
        "средний сдвиг {mean_px} против {expected_mean}"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn a_still_grid_has_zero_shift_and_no_false_edge() {
    let Some(context) = gpu_context_or_skip() else { return };
    // Сетка ровно «неподвижная камера»: сдвига нет. Окно 96×54 вплотную у левого верхнего угла сенсора (смещение 0):
    // первый пиксель выбирается в индексе мозаики ровно 0 — самый тяжёлый случай для ложного `edge_px` из-за
    // округления `f32`.
    for (label, offset_px) in [("внутри кадра", STILL_OFFSET_PX), ("вплотную к углу", (0.0, 0.0))]
    {
        let nodes_px: Vec<(f64, f64)> = (0..NODE_ROWS)
            .flat_map(|iy| {
                (0..NODE_COLS).map(move |ix| {
                    (
                        offset_px.0 + f64::from(ix) / f64::from(NODE_COLS - 1) * f64::from(OUT_W),
                        offset_px.1 + f64::from(iy) / f64::from(NODE_ROWS - 1) * f64::from(OUT_H),
                    )
                })
            })
            .collect();
        let nodes_uv = nodes_px
            .iter()
            .map(|&(x, y)| [(x / SENSOR.0) as f32, (y / SENSOR.1) as f32])
            .collect();
        let still = WarpStillReference {
            scale: [OUT_W as f32 / SENSOR_W as f32, OUT_H as f32 / SENSOR_H as f32],
            offset: [(offset_px.0 / SENSOR.0) as f32, (offset_px.1 / SENSOR.1) as f32],
        };
        let grid = VideoWarpGrid::new(NODE_COLS, NODE_ROWS, nodes_uv)
            .unwrap()
            .with_still_reference(still);
        let case = WarpRun::new(&context, &grid);
        for (column, row) in case.zones() {
            let fields = case.zone(column, row);
            assert_eq!(fields[SHIFT_MAX], 0, "{label}, зона {column},{row}: наибольший сдвиг");
            assert_eq!(fields[SHIFT_SUM], 0, "{label}, зона {column},{row}: сумма сдвигов");
            assert_eq!(fields[EDGE], 0, "{label}, зона {column},{row}: ложный edge_px");
            assert_eq!(
                fields[EDGE_OVERRUN_MAX], 0,
                "{label}, зона {column},{row}: ложный вылет"
            );
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn a_sample_a_little_beyond_the_noise_tolerance_is_an_edge_but_one_on_the_border_is_not() {
    let Some(context) = gpu_context_or_skip() else { return };
    // Окно выхода сдвинуто так, что его левый верхний пиксель выбирается на 0,02 пикселя ЗА границей мозаики: это
    // больше допуска на шум `f32` (1/128), значит левый столбец и верхняя строка кадра — край. Те же числа считает
    // CPU-эталон с тем же допуском. (Ровно на границе — прежний тест `a_still_grid_has_zero_shift_and_no_false_edge`.)
    let (grid, nodes_px) = grid_with(|_, _, (x, y)| (x - STILL_OFFSET_PX.0 - 0.02, y - STILL_OFFSET_PX.1 - 0.02));
    let case = WarpRun::new(&context, &grid);
    assert_zones_match_the_reference(&case, &nodes_px);
    let edge_total: u64 = case.zones().map(|(c, r)| u64::from(case.zone(c, r)[EDGE])).sum();
    // Левый столбец (54 пикселя) и верхняя строка (96) без общего угла считаются один раз: 54 + 96 - 1.
    assert_eq!(
        edge_total,
        u64::from(OUT_H + OUT_W - 1),
        "край — ровно первый столбец и первая строка"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn samples_leaving_the_mosaic_show_up_as_edge_and_overrun_exactly_in_the_zones_that_leave() {
    let Some(context) = gpu_context_or_skip() else { return };
    // Узлы правых колонок (ix >= 6) уезжают вправо на 70 пикселей: выходные пиксели правой трети кадра выбираются за
    // правой границей мозаики (сенсор 160, окно кончается на 128, +70 → до 198). Левые две трети остаются внутри.
    let (grid, nodes_px) = grid_with(|ix, _, (x, y)| (if ix >= 6 { x + 70.0 } else { x }, y));
    let case = WarpRun::new(&context, &grid);
    assert_zones_match_the_reference(&case, &nodes_px);
    let (mut leaving, mut staying) = (0, 0);
    for (column, row) in case.zones() {
        let fields = case.zone(column, row);
        if fields[EDGE] > 0 {
            leaving += 1;
            assert!(
                fields[EDGE_OVERRUN_MAX] > 0,
                "зона {column},{row}: края касаются, а вылета нет"
            );
        } else {
            staying += 1;
            assert_eq!(
                fields[EDGE_OVERRUN_MAX], 0,
                "зона {column},{row}: вылета быть не должно"
            );
            assert!(
                fields[EDGE_MARGIN_MIN] > 0,
                "зона {column},{row}: запас до края положителен"
            );
        }
    }
    assert!(
        leaving > 0 && staying > 0,
        "тест различает зоны: вылетают {leaving}, остаются {staying}"
    );
    // Крайний левый столбец зон далеко от правой границы: вылета нет, а крайний правый — есть.
    assert_eq!(case.zone(0, 1)[EDGE], 0);
    assert!(case.zone(case.map.columns() - 1, 1)[EDGE] > 0);
    assert_no_validation_errors(&context);
}

#[test]
fn a_grid_without_a_still_reference_is_marked_and_reports_no_invented_shift() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (with_still, nodes_px) = grid_with(|_, _, (x, y)| (x + 6.0, y - 3.0));
    // Те же узлы без «неподвижной камеры»: так строят сетку все, кто сводкой варпа не интересуется (стенды).
    let without_still = VideoWarpGrid::new(
        NODE_COLS,
        NODE_ROWS,
        nodes_px
            .iter()
            .map(|&(x, y)| [(x / SENSOR.0) as f32, (y / SENSOR.1) as f32])
            .collect(),
    )
    .unwrap();
    let bare = WarpRun::new(&context, &without_still);
    assert_eq!(bare.info().warp, WarpSummaryState::StillReferenceMissing);
    assert!(
        !bare.info().warp.has_warp_record(),
        "записи video_warp без камеры не будет"
    );
    for (column, row) in bare.zones() {
        let fields = bare.zone(column, row);
        assert_eq!(
            (fields[SHIFT_MAX], fields[SHIFT_SUM]),
            (0, 0),
            "сдвиг не считается без камеры"
        );
    }
    // Запас до края при этом считается и совпадает со сеткой с камерой (края не зависят от «неподвижной камеры»).
    let full = WarpRun::new(&context, &with_still);
    for (column, row) in full.zones() {
        assert_eq!(
            bare.zone(column, row)[EDGE_MARGIN_MIN],
            full.zone(column, row)[EDGE_MARGIN_MIN],
            "зона {column},{row}"
        );
    }
    assert_eq!(full.info().warp, WarpSummaryState::Complete);
    assert_no_validation_errors(&context);
}

#[test]
fn the_warp_summary_does_not_change_the_picture_and_the_tail_record_fields_are_the_same_as_before() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (grid, _) = grid_with(|_, _, (x, y)| (x + 6.0, y - 3.0));
    let mut with_summary = WarpRun::new(&context, &grid);
    let with_bytes = std::mem::take(&mut with_summary.run.bytes);
    let plain = with_summary.rig.run(TailSummary::Off).bytes;
    assert_eq!(with_bytes, plain, "картинка со сводкой варпа побитово равна обычной");
    // Разрез записей: поля `video_warp` — подряд идущие поля шейдера, `edge_px` общий с `video_tail`.
    assert_eq!(VIDEO_WARP_RECORD_SHADER_FIELDS, EDGE..SHIFT_SUM + 1);
    assert_eq!(
        VIDEO_WARP_SUMMARY_FIELD_NAMES.len(),
        VIDEO_WARP_RECORD_SHADER_FIELDS.len()
    );
    assert_eq!(VIDEO_WARP_SUMMARY_FIELD_NAMES[0], "edge_px");
    assert_no_validation_errors(&context);
}

#[test]
fn a_hamilton_adams_tail_has_no_warp_part_and_leaves_the_warp_fields_empty() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = params_with_exposure(0.0, false);
    let mut rig = TailRig::new(
        &context,
        synthetic_raw(&context),
        params,
        None,
        VideoTailColorMode::DualLut65,
    );
    rig.video.ensure_tail_summary().unwrap();
    let run = rig.run(TailSummary::Collect(SummaryGrid::new(4, 4).unwrap()));
    let Some(TailSummaryCollect::Ready(info)) = run.summary else {
        panic!("сводка обязана быть собрана");
    };
    assert_eq!(info.variant, TailSummaryVariant::HaDualLut);
    assert_eq!(info.warp, WarpSummaryState::NotWarped);
    assert!(!info.warp.has_warp_record());
    for zone in 0..info.zone_map.zone_count() {
        let fields = rig.readout.zone_fields(zone).unwrap();
        // Поля варпа не посчитаны: сумма, максимум и вылет — нули, а запас — предел «не измеряли».
        assert_eq!(
            (
                fields[EDGE],
                fields[EDGE_OVERRUN_MAX],
                fields[SHIFT_MAX],
                fields[SHIFT_SUM]
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(fields[EDGE_MARGIN_MIN], isp_vulkan::video::EDGE_MARGIN_CAP_Q4);
    }
    assert_no_validation_errors(&context);
}
