//! Сводка видео-хвоста (flight-recorder 01a) на реальном GPU (RADV, полная validation).
//!
//! Что доказываем (результат, а не вызов):
//! 1. **Картинка та же.** Вариант со сводкой (сетки 4×4 и 16×16, заголовок «выключено») пишет выход цепочки побайтно
//!    равным обычному хвосту — для хвостов `HA`/`warp` × `DualLut65`/`ACEScct`.
//! 2. **Числа верны.** `clipped_px` и `crushed_px` по каждой зоне ТОЧНО равны подсчёту по прочитанной картинке (код 1023
//!    и код 0 — ровно пороги шейдера); яркость — в пределах округления кодов; сумма по зонам не зависит от сетки.
//! 3. **Зоны локальны.** Насыщенный прямоугольник даёт клиппинг только в зонах, которые он пересекает.
//! 4. **Пайплайны.** Обычный `VideoFastIsp::new` пайплайнов не добавил; двойники строятся по запросу и не зависят
//!    от сетки.
//! 5. **Судьба сводки слота.** Кадр без сводки, не отправленный сабмит и повторная запись не оставляют чужих чисел.
//! 6. **Ошибки различимы.** Нет двойников, режим `Exact`, неверная сетка — отдельные отказы.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod lens_shading_support;
mod saturation_support;
mod tail_summary_support;
mod video_direct_support;

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::live_objects::LiveObjectKind;
use gpu_vulkan::raw_mosaic_preview::synthetic::SyntheticRaw10;
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryZoneMap};
use isp_model::params::IspParams;
use isp_vulkan::quality::QualityError;
use isp_vulkan::video::{
    TailSummary, TailSummaryCollect, TailSummaryUnit, TailSummaryVariant, VIDEO_TAIL_RECORD_SHADER_FIELDS,
    VIDEO_TAIL_SUMMARY_FIELD_NAMES, VideoEncoderWriteSupport, VideoTailColorMode, VideoWarpGrid, WarpSummaryState,
};
use saturation_support::viewfinder_support::{assert_no_validation_errors, gpu_context_or_skip};
use tail_summary_support::{RigRun, TailRig, luma_from_codes, pack_raw10, params_with_exposure, reference_from_codes};
use video_direct_support::{SENSOR_H, SENSOR_W, scenarios, synthetic_raw, warp_grid};

/// Поля сводки по номерам (зеркало `video_tail_summary.glsl`).
const CLIPPED: usize = 0;
const CRUSHED: usize = 1;
const OVER_RANGE: usize = 2;
const OUT_OF_GAMUT: usize = 3;
const LUMA: usize = 4;
const HIGH_LUT_WEIGHT: usize = 5;
const EDGE: usize = 6;

/// Число полей шейдера хвоста: 7 записи `video_tail` + 4 поля варпа (запись `video_warp`).
const SHADER_FIELD_COUNT: usize = 11;

/// Сенсорные коды RAW10 (зеркало `SENSOR_BLACK_CODE`/`SENSOR_WHITE_CODE`).
const BLACK_CODE: u16 = 64;
const WHITE_CODE: u16 = 1023;

/// Сцена «насыщенный прямоугольник на тёмном фоне» + чёрный прямоугольник: известные пересветы и чёрный.
fn rectangle_raw(context: &GpuContext) -> SyntheticRaw10 {
    let mut samples = vec![300_u16; (SENSOR_W * SENSOR_H) as usize];
    let mut fill = |x0: u32, x1: u32, y0: u32, y1: u32, code: u16| {
        for y in y0..y1 {
            for x in x0..x1 {
                samples[(y * SENSOR_W + x) as usize] = code;
            }
        }
    };
    fill(60, 120, 30, 70, WHITE_CODE);
    fill(0, 28, 0, 28, BLACK_CODE);
    let bytes = pack_raw10(&samples, SENSOR_W, SENSOR_H);
    SyntheticRaw10::new(context, SENSOR_W, SENSOR_H, SENSOR_W / 4 * 5, &bytes).unwrap()
}

/// Хвосты со сводкой: без точного (у него сводки нет).
fn summary_scenarios() -> Vec<(&'static str, VideoTailColorMode, IspParams, bool)> {
    scenarios()
        .into_iter()
        .filter(|(_, color_mode, _, _)| *color_mode == VideoTailColorMode::DualLut65)
        .collect()
}

/// Подтяжка пересвеченной сцены, ступеней (×1024).
const OVEREXPOSURE_EV: f32 = 10.0;

/// Хвосты × экспозиция: обычная и сильно пересвеченная сцена (у пересвеченной клиппинг массовый).
fn exposure_cases() -> Vec<(&'static str, VideoTailColorMode, IspParams, bool, f32)> {
    let mut cases = Vec::new();
    for with_warp in [false, true] {
        for ev in [0.0, OVEREXPOSURE_EV] {
            for (name, log_profile) in [("DualLut65", false), ("ACEScct", true)] {
                let params = params_with_exposure(ev, log_profile);
                cases.push((name, VideoTailColorMode::DualLut65, params, with_warp, ev));
            }
        }
    }
    cases
}

fn rig_for(
    context: &GpuContext,
    raw: SyntheticRaw10,
    params: &IspParams,
    with_warp: bool,
    color_mode: VideoTailColorMode,
    grid: &VideoWarpGrid,
) -> TailRig {
    let mut rig = TailRig::new(
        context,
        raw,
        params.clone(),
        with_warp.then(|| grid.clone()),
        color_mode,
    );
    rig.video.ensure_tail_summary().unwrap();
    rig
}

fn collected_map(run: &RigRun) -> SummaryZoneMap {
    match run.summary {
        Some(TailSummaryCollect::Ready(info)) => info.zone_map,
        other => panic!("сводка обязана быть собрана, а итог {other:?}"),
    }
}

fn zone_fields(rig: &TailRig, zone: usize) -> Vec<u64> {
    rig.readout
        .zone_fields(zone)
        .unwrap()
        .iter()
        .map(|&value| u64::from(value))
        .collect()
}

fn grid(columns: u32, rows: u32) -> SummaryGrid {
    SummaryGrid::new(columns, rows).unwrap()
}

#[test]
fn summary_variant_writes_the_same_picture_as_the_plain_tail_for_every_grid_and_header_state() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    for (name, color_mode, params, with_warp) in summary_scenarios() {
        for (scene, raw) in [
            ("probe", synthetic_raw(&context)),
            ("rectangle", rectangle_raw(&context)),
        ] {
            let mut rig = rig_for(&context, raw, &params, with_warp, color_mode, &warp);
            let plain = rig.run(TailSummary::Off).bytes;
            assert!(plain.iter().any(|&byte| byte != 0), "{name}/{scene}: кадр не чёрный");
            for (label, request) in [
                ("сетка 4×4", TailSummary::Collect(grid(4, 4))),
                ("сетка 16×16", TailSummary::Collect(grid(16, 16))),
                ("заголовок выключен", TailSummary::VariantWithSummaryDisabled),
                ("обычный снова", TailSummary::Off),
            ] {
                let run = rig.run(request);
                assert_eq!(
                    run.bytes, plain,
                    "{name}/{scene}/warp={with_warp}/{label}: картинка со сводкой отличается от обычной"
                );
            }
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn clipped_and_crushed_counts_equal_the_picture_count_in_every_zone_and_totals_do_not_depend_on_the_grid() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    for (name, color_mode, params, with_warp, ev) in exposure_cases() {
        let mut rig = rig_for(&context, rectangle_raw(&context), &params, with_warp, color_mode, &warp);
        let width = rig.target().width;
        let mut totals_per_grid = Vec::new();
        for requested in [grid(4, 4), grid(16, 16)] {
            let run = rig.run(TailSummary::Collect(requested));
            let map = collected_map(&run);
            let expected = reference_from_codes(&run.codes, width, &map);
            let luma_expected = luma_from_codes(&run.codes, width, &map);
            // Запись `video_tail` — прежние семь полей шейдера; поля варпа этот тест не проверяет.
            assert_eq!(VIDEO_TAIL_RECORD_SHADER_FIELDS, 0..VIDEO_TAIL_SUMMARY_FIELD_NAMES.len());
            let mut totals = vec![0_u64; VIDEO_TAIL_SUMMARY_FIELD_NAMES.len()];
            for (zone, (reference, luma)) in expected.iter().zip(&luma_expected).enumerate() {
                let fields = zone_fields(&rig, zone);
                assert_eq!(
                    fields[CLIPPED], reference[0],
                    "{name}/warp={with_warp}: clipped_px зоны {zone}"
                );
                assert_eq!(
                    fields[CRUSHED], reference[1],
                    "{name}/warp={with_warp}: crushed_px зоны {zone}"
                );
                // Яркость: те же коды без округления до целого кода — расхождение не больше 1 кода на пиксель.
                let tolerance = reference[2];
                assert!(
                    fields[LUMA].abs_diff(*luma) <= tolerance,
                    "{name}/warp={with_warp}: luma зоны {zone}: {} против {luma} (допуск {tolerance})",
                    fields[LUMA]
                );
                for (total, value) in totals.iter_mut().zip(&fields[VIDEO_TAIL_RECORD_SHADER_FIELDS]) {
                    *total += value;
                }
            }
            // Таблица доводит пересвет до кода 1023 (без варпа). С варпом аппаратная билинейная выборка fp16 даёт
            // 1021 даже на белом поле: клиппинг там честно нулевой. У ACEScct код 1023 — линейный AP1 выше ~222 от
            // белого, обычная сцена туда не доходит.
            if ev > 0.0 || (name != "ACEScct" && !with_warp) {
                assert!(
                    expected.iter().any(|zone| zone[0] > 0),
                    "{name}/warp={with_warp}/ev={ev}: насыщенный вход обязан дойти до кода 1023 (иначе проверка пуста)"
                );
            }
            totals_per_grid.push((map.zone_count(), totals));
        }
        assert_eq!(
            totals_per_grid[0].1, totals_per_grid[1].1,
            "{name}/warp={with_warp}: суммы по кадру не зависят от сетки (4×4 против 16×16)"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn clipped_and_crushed_pixels_appear_only_in_zones_that_the_rectangles_touch() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    let (name, color_mode, params, _) = summary_scenarios().into_iter().next().unwrap();
    let mut rig = rig_for(&context, rectangle_raw(&context), &params, false, color_mode, &warp);
    let width = rig.target().width;
    let run = rig.run(TailSummary::Collect(grid(16, 16)));
    let map = collected_map(&run);
    // Эффективная сетка урезана до числа групп: кадр маленький, и зоны — это группы 64×8 пикселей.
    assert!(
        map.zone_count() > 4,
        "{name}: нужна сетка из нескольких зон, а не {}",
        map.zone_count()
    );
    let mut zones_with_extremes = 0;
    let mut zones_without_extremes = 0;
    for row in 0..map.rows() {
        for column in 0..map.columns() {
            let zone = map.zone_index(column, row).unwrap();
            let rect = map.zone_rect(column, row).unwrap();
            let mut clipped_in_picture = 0_u64;
            let mut crushed_in_picture = 0_u64;
            for y in rect.y0..rect.y1 {
                for x in rect.x0..rect.x1 {
                    let pixel = &run.codes[(y * width + x) as usize][..3];
                    if pixel.contains(&1023) {
                        clipped_in_picture += 1;
                    }
                    if pixel.iter().all(|&code| code == 0) {
                        crushed_in_picture += 1;
                    }
                }
            }
            assert_eq!(
                zone_fields(&rig, zone)[CLIPPED],
                clipped_in_picture,
                "зона {column},{row}"
            );
            assert_eq!(
                zone_fields(&rig, zone)[CRUSHED],
                crushed_in_picture,
                "зона {column},{row}"
            );
            if clipped_in_picture + crushed_in_picture > 0 {
                zones_with_extremes += 1;
            } else {
                zones_without_extremes += 1;
            }
        }
    }
    assert!(
        zones_with_extremes > 0 && zones_without_extremes > 0,
        "пересвет и чёрный есть не во всех зонах и не ни в одной"
    );
}

#[test]
fn over_range_gamut_and_high_lut_fields_follow_the_scene() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    for (name, color_mode, params, with_warp, ev) in exposure_cases() {
        let is_log = name == "ACEScct";
        let mut rig = rig_for(&context, rectangle_raw(&context), &params, with_warp, color_mode, &warp);
        let run = rig.run(TailSummary::Collect(grid(4, 4)));
        let map = collected_map(&run);
        let total = |field: usize| rig.readout.field_total(field).unwrap();
        let pixels = u64::from(rig.target().width) * u64::from(rig.target().height);
        let units: u64 = (0..map.zone_count()).map(|zone| map.zone_units(zone).unwrap()).sum();
        assert_eq!(units, pixels, "{name}: зоны покрывают кадр ровно");
        assert!(
            total(OVER_RANGE) <= pixels && total(OUT_OF_GAMUT) <= pixels,
            "{name}: поля — число пикселей"
        );
        // ACEScct: подтяжка на 10 ступеней уводит насыщенный прямоугольник выше кода 1 (линейный AP1 > ~222), а тёмный
        // фон остаётся ниже. У двойной таблицы подтяжка двигает кривую тона, а не вход таблицы (белый сенсора остаётся
        // белым), и сам белый лежит внутри диапазона шейпера: положительный случай `over_range_px` здесь на ПК не
        // воспроизвести (его закрывает только разбор шейдера), проверяем лишь, что счёт не выдумывает пересвет.
        if is_log && ev > 0.0 {
            assert!(
                total(OVER_RANGE) > 0,
                "{name}/warp={with_warp}: яркая сцена обязана выйти за верх кодирования"
            );
            assert!(
                total(OVER_RANGE) < pixels,
                "{name}/warp={with_warp}: тёмный фон остаётся в диапазоне"
            );
        } else {
            assert_eq!(
                total(OVER_RANGE),
                0,
                "{name}/warp={with_warp}: обычная сцена внутри таблицы"
            );
        }
        if is_log {
            assert_eq!(
                total(HIGH_LUT_WEIGHT),
                0,
                "ACEScct: таблиц нет, вес верхней таблицы всегда 0"
            );
        } else {
            // Вес верхней таблицы: сумма q255 по пикселям, не больше 255 на пиксель, и по 4 пикселя на ячейку.
            assert!(
                total(HIGH_LUT_WEIGHT) > 0,
                "{name}: у двойной таблицы вес верхней не нулевой"
            );
            assert!(total(HIGH_LUT_WEIGHT) <= 255 * pixels);
            assert_eq!(total(HIGH_LUT_WEIGHT) % 4, 0, "вклад даётся по 4 пикселя ячейки сразу");
        }
        if !with_warp {
            assert_eq!(total(EDGE), 0, "{name}: без варпа край всегда 0");
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn warp_sampling_outside_the_mosaic_is_counted_as_edge_pixels() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (cols, rows) = (9_u32, 9_u32);
    // Сетка растягивает кадр шире мозаики (−0.2..1.2): внешние пиксели выбираются за её краем и прижимаются.
    let wild_nodes = (0..rows)
        .flat_map(|iy| {
            (0..cols).map(move |ix| {
                let u = ix as f32 / (cols - 1) as f32;
                let v = iy as f32 / (rows - 1) as f32;
                [-0.2 + 1.4 * u, -0.2 + 1.4 * v]
            })
        })
        .collect();
    let wild = VideoWarpGrid::new(cols, rows, wild_nodes).unwrap();
    let tame = warp_grid();
    let (_, color_mode, params, _) = summary_scenarios().into_iter().find(|case| case.3).unwrap();
    let edge_of = |grid: &VideoWarpGrid| {
        let mut rig = TailRig::new(
            &context,
            synthetic_raw(&context),
            params.clone(),
            Some(grid.clone()),
            color_mode,
        );
        rig.video.ensure_tail_summary().unwrap();
        let run = rig.run(TailSummary::Collect(grid_4x4()));
        assert!(matches!(run.summary, Some(TailSummaryCollect::Ready(_))));
        rig.readout.field_total(EDGE).unwrap()
    };
    assert_eq!(edge_of(&tame), 0, "узлы внутри мозаики: края нет");
    let wild_edge = edge_of(&wild);
    assert!(wild_edge > 0, "выход за мозаику обязан быть посчитан");
    let pixels = 96 * 54;
    assert!(
        wild_edge < pixels,
        "центр кадра внутри мозаики: край — не весь кадр ({wild_edge} из {pixels})"
    );
}

fn grid_4x4() -> SummaryGrid {
    grid(4, 4)
}

#[test]
fn collect_reports_the_variant_unit_and_effective_grid_of_the_recorded_frame() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    for (name, color_mode, params, with_warp) in summary_scenarios() {
        let mut rig = rig_for(&context, synthetic_raw(&context), &params, with_warp, color_mode, &warp);
        let run = rig.run(TailSummary::Collect(grid(16, 16)));
        let Some(TailSummaryCollect::Ready(info)) = run.summary else {
            panic!("{name}: сводка обязана быть собрана");
        };
        let expected_variant = match (name, with_warp) {
            ("DualLut65", false) => TailSummaryVariant::HaDualLut,
            ("DualLut65", true) => TailSummaryVariant::WarpDualLut,
            ("ACEScct", false) => TailSummaryVariant::HaAcescct,
            _ => TailSummaryVariant::WarpAcescct,
        };
        assert_eq!(info.variant, expected_variant);
        assert_eq!(info.unit, TailSummaryUnit::Pixel);
        assert_eq!(info.unit.name(), "px");
        // 16×16 запрошено, а групп 64×8 пикселей на кадре меньше: сетка урезана.
        let target = rig.target();
        let groups_x = (target.width / 2).div_ceil(32);
        let groups_y = (target.height / 2).div_ceil(4);
        assert_eq!(
            (info.zone_map.columns(), info.zone_map.rows()),
            (16.min(groups_x), 16.min(groups_y))
        );
        // Шейдер хвоста считает 11 полей (7 записи `video_tail` + 4 поля варпа записи `video_warp`), даже у хвоста без
        // варпа (там поля варпа — нули).
        assert_eq!(rig.readout.field_count(), SHADER_FIELD_COUNT);
        // Сетка стенда `warp_grid()` без «неподвижной камеры»: у варпа поля варпа не полны, и это видно.
        let expected_warp = if with_warp {
            WarpSummaryState::StillReferenceMissing
        } else {
            WarpSummaryState::NotWarped
        };
        assert_eq!(info.warp, expected_warp, "{name}");
    }
}

#[test]
fn building_twins_adds_pipelines_once_and_grid_size_or_plain_frames_add_none() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    let (_, color_mode, params, with_warp) = summary_scenarios().into_iter().next().unwrap();
    let baseline = context.live_objects().count(LiveObjectKind::Pipeline);
    let mut rig = TailRig::new(
        &context,
        synthetic_raw(&context),
        params,
        with_warp.then_some(warp),
        color_mode,
    );
    let plain_built = context.live_objects().count(LiveObjectKind::Pipeline);
    assert!(plain_built > baseline, "обычный VideoFastIsp строит свои пайплайны");
    assert!(!rig.video.has_tail_summary());
    // Кадры без сводки двойников не строят и не требуют.
    rig.run(TailSummary::Off);
    assert_eq!(context.live_objects().count(LiveObjectKind::Pipeline), plain_built);
    rig.video.ensure_tail_summary().unwrap();
    let with_twins = context.live_objects().count(LiveObjectKind::Pipeline);
    // 4 основы тона + ACEScct на хвост без варпа и с варпом, один выход (`PreviewOnly`).
    assert_eq!(with_twins - plain_built, 10, "двойники: 2 × (4 основы тона + ACEScct)");
    rig.video.ensure_tail_summary().unwrap();
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline),
        with_twins,
        "повторный запрос идемпотентен"
    );
    for requested in [grid(4, 4), grid(16, 16), grid(8, 8)] {
        rig.run(TailSummary::Collect(requested));
        assert_eq!(
            context.live_objects().count(LiveObjectKind::Pipeline),
            with_twins,
            "смена сетки пайплайнов не добавляет"
        );
    }
    drop(rig);
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline),
        baseline,
        "ничего не течёт"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn disabled_header_variant_writes_the_same_picture_and_leaves_nothing_to_collect() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    for (name, color_mode, params, with_warp) in summary_scenarios() {
        let mut rig = rig_for(&context, rectangle_raw(&context), &params, with_warp, color_mode, &warp);
        let plain = rig.run(TailSummary::Off).bytes;
        // Сначала включённый кадр: накопители непустые.
        rig.run(TailSummary::Collect(grid(4, 4)));
        let mut raw = vec![0_u32; 256 * SHADER_FIELD_COUNT];
        rig.video
            .read_raw_tail_summary_accumulators_for_tests(0, &mut raw)
            .unwrap();
        assert!(
            raw.iter().any(|&word| word != 0),
            "{name}: включённая сводка обязана что-то накопить"
        );
        let disabled = rig.run(TailSummary::VariantWithSummaryDisabled);
        assert_eq!(
            disabled.bytes, plain,
            "{name}: картинка при выключенном заголовке та же"
        );
        assert_eq!(
            disabled.summary,
            Some(TailSummaryCollect::NothingPending),
            "{name}: собирать нечего"
        );
        rig.video
            .read_raw_tail_summary_accumulators_for_tests(0, &mut raw)
            .unwrap();
        assert!(
            raw.iter().all(|&word| word == 0),
            "{name}: шейдер с нулевым заголовком ничего не пишет"
        );
    }
    assert_no_validation_errors(&context);
}

#[test]
fn pending_summary_never_leaks_into_a_frame_without_summary_or_after_a_rollback() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    let (_, color_mode, params, with_warp) = summary_scenarios().into_iter().next().unwrap();
    let mut rig = rig_for(&context, rectangle_raw(&context), &params, with_warp, color_mode, &warp);
    // Кадр со сводкой не собран, следующий кадр слота — без сводки: старые числа не достанутся никому.
    rig.record_frame(TailSummary::Collect(grid(4, 4))).unwrap();
    rig.record_frame(TailSummary::Off).unwrap();
    let mut readout = gpu_vulkan::shader_summary::SummaryReadout::new();
    assert_eq!(
        rig.video.collect_tail_summary(0, &mut readout).unwrap(),
        TailSummaryCollect::NothingPending
    );
    assert_eq!(readout.zone_map(), None, "приёмник не тронут");
    // Не отправленный сабмит: ожидание снимается.
    rig.record_frame(TailSummary::Collect(grid(4, 4))).unwrap();
    rig.video.note_frame_not_submitted(0);
    assert_eq!(
        rig.video.collect_tail_summary(0, &mut readout).unwrap(),
        TailSummaryCollect::NothingPending
    );
    // И следующий честный кадр собирается как обычно.
    let run = rig.run(TailSummary::Collect(grid(4, 4)));
    let map = collected_map(&run);
    let expected = reference_from_codes(&run.codes, rig.target().width, &map);
    for (zone, reference) in expected.iter().enumerate() {
        assert_eq!(zone_fields(&rig, zone)[CLIPPED], reference[0]);
    }
    assert_no_validation_errors(&context);
}

#[test]
fn requests_that_cannot_be_served_fail_with_distinct_errors_before_any_command_is_recorded() {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    let (_, color_mode, params, with_warp) = summary_scenarios().into_iter().next().unwrap();
    // Двойники не построены: запрос сводки — отказ конфигурации, сбор — тоже (а не «нечего собирать»).
    let mut rig = TailRig::new(
        &context,
        synthetic_raw(&context),
        params.clone(),
        with_warp.then(|| warp.clone()),
        color_mode,
    );
    let error = rig.record_frame(TailSummary::Collect(grid(4, 4))).unwrap_err();
    assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
    let error = rig.record_frame(TailSummary::VariantWithSummaryDisabled).unwrap_err();
    assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
    let mut readout = gpu_vulkan::shader_summary::SummaryReadout::new();
    let error = rig.video.collect_tail_summary(0, &mut readout).unwrap_err();
    assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
    // Отказанный кадр ничего не испортил: обычный кадр проходит.
    assert!(!rig.run(TailSummary::Off).bytes.is_empty());
    // Точный хвост сводки не имеет.
    let mut exact = TailRig::new(
        &context,
        synthetic_raw(&context),
        params,
        with_warp.then_some(warp),
        VideoTailColorMode::Exact,
    );
    let error = exact.video.ensure_tail_summary().unwrap_err();
    assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
    let error = exact.record_frame(TailSummary::Collect(grid(4, 4))).unwrap_err();
    assert!(matches!(error, QualityError::InvalidConfig { .. }), "{error:?}");
    assert!(!exact.run(TailSummary::Off).bytes.is_empty());
    assert_no_validation_errors(&context);
}

/// Какой набор прямых пайплайнов проверяется (и как его заказывает шаг).
#[derive(Debug, Clone, Copy)]
struct DirectSet {
    encoder_write: VideoEncoderWriteSupport,
    full_picture: bool,
}

/// Для каждого сценария с экспозицией: двойник со сводкой пишет И картинку цепочки, И картинку кодера побитово как
/// обычный хвост того же набора, сводка собирается, а её числа согласованы с картинкой кодера.
fn assert_direct_set_summary_twin_is_bit_identical(set: DirectSet) {
    let Some(context) = gpu_context_or_skip() else { return };
    let warp = warp_grid();
    for (name, color_mode, params, with_warp, ev) in exposure_cases() {
        if ev == 0.0 {
            continue;
        }
        let Some(mut rig) = TailRig::with_direct_encoder(
            &context,
            rectangle_raw(&context),
            params.clone(),
            with_warp.then(|| warp.clone()),
            color_mode,
            set.encoder_write,
        ) else {
            eprintln!("пропуск: устройство без 10-битного storage или записи без формата");
            return;
        };
        if set.full_picture {
            rig.request_full_picture();
        }
        rig.video.ensure_tail_summary().unwrap();
        let plain = rig.run(TailSummary::Off);
        let with_summary = rig.run(TailSummary::Collect(grid(4, 4)));
        let label = format!("{name}/warp={with_warp}/{set:?}");
        assert_eq!(with_summary.bytes, plain.bytes, "{label}: картинка цепочки та же");
        assert_eq!(
            with_summary.encoder_codes, plain.encoder_codes,
            "{label}: картинка кодера побитово та же"
        );
        assert!(
            plain
                .encoder_codes
                .as_ref()
                .is_some_and(|codes| codes.iter().any(|pixel| pixel[..3].iter().any(|&c| c > 0))),
            "{label}: картинка кодера не пуста"
        );
        // Сводка считается по полному выходу цепочки и не зависит от размера превью: эталон — картинка кодера
        // (полный размер, 10 бит), а не половинное превью.
        let map = collected_map(&with_summary);
        let width = rig.target().width;
        let reference = reference_from_codes(with_summary.encoder_codes.as_ref().unwrap(), width, &map);
        for (zone, expected) in reference.iter().enumerate() {
            let fields = zone_fields(&rig, zone);
            assert_eq!(fields[CLIPPED], expected[0], "{label}: clipped_px зоны {zone}");
            assert_eq!(fields[CRUSHED], expected[1], "{label}: crushed_px зоны {zone}");
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn direct_encoder_variants_keep_picture_and_encoder_image_and_collect_the_same_summary() {
    for encoder_write in [
        VideoEncoderWriteSupport::Direct,
        VideoEncoderWriteSupport::DirectWithHalfPreview,
    ] {
        assert_direct_set_summary_twin_is_bit_identical(DirectSet {
            encoder_write,
            full_picture: false,
        });
    }
}

/// Третий набор прямых пайплайнов — «полная картинка + картинка кодера» (фото во время записи при половинном превью):
/// его двойник тоже обязан писать кадр побитово как обычный.
#[test]
fn the_full_picture_direct_set_keeps_picture_and_encoder_image_and_collects_the_same_summary() {
    assert_direct_set_summary_twin_is_bit_identical(DirectSet {
        encoder_write: VideoEncoderWriteSupport::DirectWithHalfPreview,
        full_picture: true,
    });
}

/// Цена сборки двойников хвоста (30 пайплайнов) на ПК: «холодно» — первый хвост устройства, «тёпло» — второй на том же
/// устройстве. Числа печатаются для отчёта (`--nocapture`); проверяется, что двойники действительно построены.
#[test]
fn building_the_tail_twins_cost_is_measured_cold_and_warm() {
    let Some(context) = gpu_context_or_skip() else { return };
    let (_, color_mode, params, with_warp) = summary_scenarios().into_iter().find(|case| case.3).unwrap();
    let mut build_ms = Vec::new();
    for _ in 0..2 {
        let mut rig = TailRig::new(
            &context,
            synthetic_raw(&context),
            params.clone(),
            with_warp.then(warp_grid),
            color_mode,
        );
        assert!(!rig.video.has_tail_summary());
        let started = std::time::Instant::now();
        rig.video.ensure_tail_summary().unwrap();
        build_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        assert!(rig.video.has_tail_summary(), "двойники построены");
    }
    println!(
        "video tail twins build: cold {:.1} ms, warm {:.1} ms",
        build_ms[0], build_ms[1]
    );
    assert_no_validation_errors(&context);
}
