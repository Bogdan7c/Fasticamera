//! Сводка уровней переднего прохода (flight-recorder 01a, стадия `front_levels`) на реальном GPU (RADV, validation).
//!
//! Что доказываем (результат, а не вызов):
//! 1. **Картинка та же.** Близнец со сводкой (сетки 4×4 и 16×16, заголовок «выключено») пишет ячейковую мозаику и
//!    статистику AWB побитово равными обычному проходу — 1:1 и area-box × RAW10/RAW16 × AWB выключен/включён
//!    (все восемь SPIR-V близнецов переднего прохода исполняются под validation).
//! 2. **Сводка собрана тем, чем надо.** Вариант, единица, эффективная сетка, число полей; суммы по полю не зависят от сетки.
//! 3. **Пайплайны.** `ViewfinderFrontPass::new` близнецов не строит; запрос строит ровно по шесть на режим выборки один
//!    раз; кадры без сводки и смена сетки пайплайнов не добавляют.
//! 4. **Судьба сводки слота.** Кадр без сводки и не отправленный сабмит не оставляют чужих чисел.
//! 5. **Ошибки различимы.** Нет близнецов, `FloatPlane`, слишком маленькая группа — отдельные отказы до записи команд.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod front_summary_support;
mod lens_shading_support;
mod viewfinder_support;

use front_summary_support::{FrontRig, RectangleScene};
use gpu_vulkan::live_objects::LiveObjectKind;
use gpu_vulkan::shader_summary::SummaryGrid;
use isp_model::cfa::BayerPattern;
use isp_model::params::IspParams;
use isp_vulkan::viewfinder::front_pass::summary::{FRONT_LEVELS_SUMMARY_FIELD_NAMES, FrontLevelsCollect, FrontSummary};
use isp_vulkan::viewfinder::front_pass::summary_pipelines::FrontLevelsTwinSet;
use isp_vulkan::viewfinder::{
    FrontPassAwbMode, FrontPassOutputStorage, PreviewSamplingMode, ViewfinderError, ViewfinderFrontPass,
    ViewfinderFrontPassConfig,
};
use lens_shading_support::{asymmetric_map, with_map};
use viewfinder_support::{ParamsSpec, SourceLayout, assert_no_validation_errors, gpu_context_or_skip};

fn scene_params() -> IspParams {
    ParamsSpec {
        pattern: BayerPattern::RGGB,
        ..ParamsSpec::default()
    }
    .build()
}

fn grid(columns: u32, rows: u32) -> SummaryGrid {
    SummaryGrid::new(columns, rows).unwrap()
}

/// Стенды всех режимов: (имя, 1:1 или area-box, источник).
fn rigs(context: &gpu_vulkan::context::GpuContext, params: &IspParams) -> Vec<(String, FrontRig, bool)> {
    let raw = RectangleScene::standard().raw_frame(BayerPattern::RGGB);
    let mut rigs = Vec::new();
    for (area, area_name) in [(false, "1:1"), (true, "area-box")] {
        for (layout, layout_name) in [
            (SourceLayout::Raw16, "RAW16"),
            (SourceLayout::Raw10 { padding_bytes: 0 }, "RAW10"),
        ] {
            let rig = if area {
                FrontRig::area(context, &raw, layout, params.clone())
            } else {
                FrontRig::native(context, &raw, layout, params.clone())
            };
            rigs.push((format!("{area_name} {layout_name}"), rig, area));
        }
    }
    rigs
}

#[test]
fn summary_twins_write_the_same_picture_and_awb_as_the_plain_pass_for_every_mode_grid_and_header_state() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = scene_params();
    for (name, mut rig, area) in rigs(&context, &params) {
        rig.front.ensure_levels_summary().unwrap();
        assert_eq!(
            matches!(rig.plan.sampling, PreviewSamplingMode::AreaBox { .. }),
            area,
            "{name}: план обязан давать нужный режим выборки"
        );
        for awb in [FrontPassAwbMode::Skip, FrontPassAwbMode::Compute] {
            let plain = rig.run(FrontSummary::Off, awb);
            assert!(plain.summary.is_none(), "{name}: без запроса сбора нет");
            assert!(
                plain.texels.iter().flatten().any(|&value| value > 0.0),
                "{name}: картинка не пуста"
            );
            assert_eq!(plain.awb.is_some(), awb == FrontPassAwbMode::Compute, "{name}");
            for request in [
                FrontSummary::Collect(grid(4, 4)),
                FrontSummary::Collect(grid(16, 16)),
                FrontSummary::VariantWithSummaryDisabled,
            ] {
                let twin = rig.run(request, awb);
                assert_eq!(
                    twin.texel_bits(),
                    plain.texel_bits(),
                    "{name} {awb:?} {request:?}: картинка близнеца обязана совпасть побитово"
                );
                assert_eq!(twin.awb, plain.awb, "{name} {awb:?} {request:?}: статистика AWB та же");
                if request == FrontSummary::VariantWithSummaryDisabled {
                    assert_eq!(twin.summary, Some(FrontLevelsCollect::NothingPending), "{name}");
                }
            }
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn collect_reports_variant_unit_effective_grid_and_grid_independent_totals() {
    let Some(context) = gpu_context_or_skip() else { return };
    let params = scene_params();
    for (name, mut rig, area) in rigs(&context, &params) {
        rig.front.ensure_levels_summary().unwrap();
        let mut totals = Vec::new();
        for requested in [grid(4, 4), grid(16, 16)] {
            let run = rig.run(FrontSummary::Collect(requested), FrontPassAwbMode::Skip);
            let FrontLevelsCollect::Ready(info) = run.summary.unwrap() else {
                panic!("{name}: сводка обязана быть собрана");
            };
            assert_eq!(
                info.variant.name(),
                if area { "front_pass_area" } else { "front_pass_native" }
            );
            assert_eq!(info.unit.name(), "cell");
            let shape = info.zone_map.shape();
            assert_eq!(
                (info.zone_map.columns(), info.zone_map.rows()),
                (
                    requested.columns().min(shape.group_count().x),
                    requested.rows().min(shape.group_count().y)
                ),
                "{name}: эффективная сетка = запрошенная, урезанная до числа групп"
            );
            // Выход прохода в ячейках — это именно размер выхода карты зон.
            assert_eq!(
                (shape.output_extent().width, shape.output_extent().height),
                (rig.plan.output_cells.width, rig.plan.output_cells.height),
                "{name}"
            );
            assert_eq!(rig.readout.field_count(), FRONT_LEVELS_SUMMARY_FIELD_NAMES.len());
            totals.push(
                (0..FRONT_LEVELS_SUMMARY_FIELD_NAMES.len())
                    .map(|field| rig.readout.field_total(field).unwrap())
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(totals[0], totals[1], "{name}: суммы по полям не зависят от сетки зон");
        assert!(
            totals[0][0] > 0,
            "{name}: насыщенный прямоугольник виден в sensor_clipped_cells"
        );
        assert!(
            totals[0][1] > 0,
            "{name}: прямоугольник ниже чёрного виден в below_black_cells"
        );
        assert!(totals[0][3] > 0, "{name}: яркость накоплена");
    }
    assert_no_validation_errors(&context);
}

#[test]
fn shading_gain_sum_is_exactly_256_per_cell_without_a_map_and_grows_with_one() {
    let Some(context) = gpu_context_or_skip() else { return };
    let raw = RectangleScene::standard().raw_frame(BayerPattern::RGGB);
    let mut flat = FrontRig::native(&context, &raw, SourceLayout::Raw10 { padding_bytes: 0 }, scene_params());
    flat.front.ensure_levels_summary().unwrap();
    let run = flat.run(FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip);
    let cells = u64::from(flat.plan.output_cells.width) * u64::from(flat.plan.output_cells.height);
    let shading_field = FRONT_LEVELS_SUMMARY_FIELD_NAMES
        .iter()
        .position(|&name| name == "shading_gain_q256_sum")
        .unwrap();
    assert_eq!(
        flat.readout.field_total(shading_field),
        Some(256 * cells),
        "усиление 1 без карты"
    );
    drop(run);

    let params = with_map(&scene_params(), &asymmetric_map(17, 13));
    let mut shaded = FrontRig::native(&context, &raw, SourceLayout::Raw10 { padding_bytes: 0 }, params);
    shaded.front.ensure_levels_summary().unwrap();
    shaded.run(FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip);
    let total = shaded.readout.field_total(shading_field).unwrap();
    assert!(
        total > 256 * cells,
        "карта усилений >= 1 с явным виньетированием: {total} против {}",
        256 * cells
    );
    // Карта доходит до ~2,35 в углу: среднее усиление по кадру заведомо ниже потолка шейдера (16×).
    assert!(total < 4096 * cells);
    assert_no_validation_errors(&context);
}

#[test]
fn building_twins_adds_pipelines_once_and_grid_size_or_plain_frames_add_none() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects().count(LiveObjectKind::Pipeline);
    let raw = RectangleScene::standard().raw_frame(BayerPattern::RGGB);
    let mut rig = FrontRig::native(&context, &raw, SourceLayout::Raw16, scene_params());
    let plain_built = context.live_objects().count(LiveObjectKind::Pipeline);
    assert!(plain_built > baseline, "обычный проход строит свои пайплайны");
    assert!(!rig.front.has_levels_summary());
    // Кадры без сводки близнецов не строят и не требуют.
    rig.run(FrontSummary::Off, FrontPassAwbMode::Skip);
    assert_eq!(context.live_objects().count(LiveObjectKind::Pipeline), plain_built);
    rig.front.ensure_levels_summary().unwrap();
    let with_twins = context.live_objects().count(LiveObjectKind::Pipeline);
    assert_eq!(
        with_twins - plain_built,
        2 * FrontLevelsTwinSet::PIPELINE_COUNT,
        "близнецы: два режима выборки × (RAW10/RAW16 × без AWB / AWB single / AWB general)"
    );
    rig.front.ensure_levels_summary().unwrap();
    assert_eq!(
        context.live_objects().count(LiveObjectKind::Pipeline),
        with_twins,
        "идемпотентно"
    );
    for requested in [grid(4, 4), grid(16, 16), grid(8, 8)] {
        rig.run(FrontSummary::Collect(requested), FrontPassAwbMode::Compute);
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
fn pending_summary_never_leaks_into_a_frame_without_summary_or_after_a_rollback() {
    let Some(context) = gpu_context_or_skip() else { return };
    let raw = RectangleScene::standard().raw_frame(BayerPattern::RGGB);
    let mut rig = FrontRig::native(&context, &raw, SourceLayout::Raw16, scene_params());
    rig.front.ensure_levels_summary().unwrap();

    // Сводка записана, но не собрана; следующий кадр без сводки её снимает.
    rig.record_frame(FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip)
        .unwrap();
    rig.record_frame(FrontSummary::Off, FrontPassAwbMode::Skip).unwrap();
    assert_eq!(
        rig.front.collect_levels_summary(0, &mut rig.readout).unwrap(),
        FrontLevelsCollect::NothingPending
    );
    assert!(
        rig.readout.zone_map().is_none(),
        "приёмник не тронут: нет ложной нулевой сводки"
    );

    // Сабмит не отправлен: ожидание снимается без чтения.
    rig.record_frame(FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip)
        .unwrap();
    rig.front.note_frame_not_submitted(0);
    assert_eq!(
        rig.front.collect_levels_summary(0, &mut rig.readout).unwrap(),
        FrontLevelsCollect::NothingPending
    );

    // Повторная запись слота подряд: собирается последняя, ровно один раз.
    rig.record_frame(FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip)
        .unwrap();
    rig.record_frame(FrontSummary::Collect(grid(8, 8)), FrontPassAwbMode::Skip)
        .unwrap();
    let FrontLevelsCollect::Ready(info) = rig.front.collect_levels_summary(0, &mut rig.readout).unwrap() else {
        panic!("последняя запись слота обязана собраться");
    };
    let groups = info.zone_map.shape().group_count();
    assert_eq!(
        (info.zone_map.columns(), info.zone_map.rows()),
        (8.min(groups.x), 8.min(groups.y)),
        "собрана сводка именно последней записи (сетка 8×8), а не первой (4×4)"
    );
    assert_eq!(
        rig.front.collect_levels_summary(0, &mut rig.readout).unwrap(),
        FrontLevelsCollect::NothingPending,
        "собранная сводка не отдаётся второй раз"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn disabled_header_variant_leaves_nothing_to_collect_and_the_accumulators_zero() {
    let Some(context) = gpu_context_or_skip() else { return };
    let raw = RectangleScene::standard().raw_frame(BayerPattern::RGGB);
    let mut rig = FrontRig::native(&context, &raw, SourceLayout::Raw16, scene_params());
    rig.front.ensure_levels_summary().unwrap();
    // Сначала настоящая сводка (накопители ненулевые), затем «выключено»: шейдер обязан не добавить ничего.
    rig.run(FrontSummary::Collect(grid(4, 4)), FrontPassAwbMode::Skip);
    let run = rig.run(FrontSummary::VariantWithSummaryDisabled, FrontPassAwbMode::Skip);
    assert_eq!(run.summary, Some(FrontLevelsCollect::NothingPending));
    let mut words = vec![u32::MAX; 16 * 16 * FRONT_LEVELS_SUMMARY_FIELD_NAMES.len()];
    rig.front
        .read_raw_levels_summary_accumulators_for_tests(0, &mut words)
        .unwrap();
    assert!(
        words.iter().all(|&word| word == 0),
        "накопители обнулены командой и шейдер их не тронул"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn requests_that_cannot_be_served_fail_with_distinct_errors_before_any_command_is_recorded() {
    let Some(context) = gpu_context_or_skip() else { return };
    let raw = RectangleScene::standard().raw_frame(BayerPattern::RGGB);
    let mut rig = FrontRig::native(&context, &raw, SourceLayout::Raw16, scene_params());
    // Запрос без близнецов — отказ конфигурации, а не молчаливый `Off`; выход не выделен, кадр не записан.
    for request in [
        FrontSummary::Collect(grid(4, 4)),
        FrontSummary::VariantWithSummaryDisabled,
    ] {
        let error = rig.record_frame(request, FrontPassAwbMode::Skip).unwrap_err();
        assert!(matches!(error, ViewfinderError::InvalidConfig { .. }), "{error:?}");
    }
    assert!(matches!(
        rig.front.current_cleaned_mosaic(),
        isp_vulkan::normalized_plane::CleanedMosaic::Absent
    ));
    let mut words = [0_u32; 1];
    assert!(
        rig.front.collect_levels_summary(0, &mut rig.readout).is_err(),
        "сбор без близнецов — отдельный отказ, не «нечего собирать»"
    );
    assert!(
        rig.front
            .read_raw_levels_summary_accumulators_for_tests(0, &mut words)
            .is_err()
    );

    // Плоскостной выход (`FloatPlane`) близнецов не имеет.
    let mut float_plane = ViewfinderFrontPass::new(&context, &ViewfinderFrontPassConfig::default()).unwrap();
    assert_eq!(float_plane_storage(), FrontPassOutputStorage::FloatPlane);
    let error = float_plane.ensure_levels_summary().unwrap_err();
    assert!(matches!(error, ViewfinderError::InvalidConfig { .. }), "{error:?}");
    assert!(!float_plane.has_levels_summary());

    // Группа меньше числа полей (поле `i` сбрасывает нить `i`).
    let tiny_group = isp_vulkan::viewfinder::WorkgroupSizeConfig { x: 2, y: 2 };
    let mut tiny = ViewfinderFrontPass::new(
        &context,
        &ViewfinderFrontPassConfig {
            output_storage: FrontPassOutputStorage::CellImageDn,
            workgroup_size: tiny_group,
            ..ViewfinderFrontPassConfig::default()
        },
    )
    .unwrap();
    let error = tiny.ensure_levels_summary().unwrap_err();
    assert!(matches!(error, ViewfinderError::InvalidConfig { .. }), "{error:?}");
    assert!(!tiny.has_levels_summary());

    // Слот вне кольца при сборе — отказ слота, а не паника.
    rig.front.ensure_levels_summary().unwrap();
    assert!(rig.front.collect_levels_summary(7, &mut rig.readout).is_err());
    drop((float_plane, tiny));
    assert_no_validation_errors(&context);
}

fn float_plane_storage() -> FrontPassOutputStorage {
    ViewfinderFrontPassConfig::default().output_storage
}
