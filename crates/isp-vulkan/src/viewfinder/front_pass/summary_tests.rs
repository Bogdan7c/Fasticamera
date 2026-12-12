//! Тесты чистой части сводки уровней: словарь, решение «что делает кадр», защита от переполнения `u32`.
//! GPU-часть (картинка та же, числа верны, пайплайны, судьба слота) — `tests/viewfinder_front_summary.rs`.

use gpu_vulkan::shader_summary::{SummaryActivation, SummaryError, SummaryFields, SummaryGrid};

use super::*;

/// Выход 4608×3456 → 2304×1728 ячеек: наибольшая мозаика по умолчанию (`LargestMosaicConfig`) в ячейках.
const LARGE_OUTPUT_CELLS: (u32, u32) = (2304, 1728);
/// Группа продукта 32×4 ячейки.
const PRODUCT_LOCAL_CELLS: (u32, u32) = (32, 4);

fn dispatch(output_cells: (u32, u32), sampling: FrontLevelsSampling) -> FrontLevelsDispatch {
    FrontLevelsDispatch {
        output_cells,
        local_cells: PRODUCT_LOCAL_CELLS,
        sampling,
    }
}

fn grid(columns: u32, rows: u32) -> SummaryGrid {
    SummaryGrid::new(columns, rows).unwrap()
}

#[test]
fn field_names_are_the_five_documented_fields_and_pass_the_mechanism_rules() {
    assert_eq!(
        FRONT_LEVELS_SUMMARY_FIELD_NAMES,
        [
            "sensor_clipped_cells",
            "below_black_cells",
            "wb_clipped_cells",
            "level_q1023_sum",
            "shading_gain_q256_sum",
        ]
    );
    assert!(SummaryFields::new(FRONT_LEVELS_SUMMARY_FIELD_NAMES).is_ok());
}

#[test]
fn variant_names_and_unit_are_the_journal_vocabulary() {
    let name = |producer, sampling| FrontLevelsVariant { producer, sampling }.name();
    assert_eq!(
        name(FrontLevelsProducer::FrontPass, FrontLevelsSampling::Native),
        "front_pass_native"
    );
    assert_eq!(
        name(FrontLevelsProducer::FrontPass, FrontLevelsSampling::Area),
        "front_pass_area"
    );
    assert_eq!(
        name(FrontLevelsProducer::DenoisePack, FrontLevelsSampling::Native),
        "denoise_pack_native"
    );
    assert_eq!(
        name(FrontLevelsProducer::DenoisePack, FrontLevelsSampling::Area),
        "denoise_pack_area"
    );
    assert_eq!(FrontLevelsUnit::Cell.name(), "cell");
}

#[test]
fn off_request_plans_the_plain_pipelines_whatever_the_dispatch() {
    let plan = plan_levels_summary(
        FrontLevelsProducer::FrontPass,
        FrontSummary::Off,
        dispatch(LARGE_OUTPUT_CELLS, FrontLevelsSampling::Native),
    )
    .unwrap();
    assert_eq!(plan, FrontLevelsPlan::Plain);
    assert_eq!(plan.flavor(), FrontLevelsFlavor::Plain);
}

#[test]
fn collect_request_plans_a_twin_with_the_requested_grid_and_the_pass_variant() {
    let plan = plan_levels_summary(
        FrontLevelsProducer::DenoisePack,
        FrontSummary::Collect(grid(4, 4)),
        dispatch(LARGE_OUTPUT_CELLS, FrontLevelsSampling::Area),
    )
    .unwrap();
    assert_eq!(plan.flavor(), FrontLevelsFlavor::SummaryTwin);
    let FrontLevelsPlan::Twin {
        activation: SummaryActivation::Collect { grid: planned, shape },
        variant,
    } = plan
    else {
        panic!("ожидался близнец со сбором, получено {plan:?}");
    };
    assert_eq!(planned, grid(4, 4));
    assert_eq!(variant.name(), "denoise_pack_area");
    // 2304/32 = 72 группы по X, 1728/4 = 432 по Y; группа 32×4 ячеек.
    assert_eq!((shape.group_count().x, shape.group_count().y), (72, 432));
    assert_eq!((shape.group_extent().width, shape.group_extent().height), (32, 4));
}

#[test]
fn disabled_header_request_plans_a_twin_that_collects_nothing_and_skips_the_overflow_check() {
    // Заголовок «выключено» — шейдер ничего не складывает, поэтому и сетка не проверяется.
    let plan = plan_levels_summary(
        FrontLevelsProducer::FrontPass,
        FrontSummary::VariantWithSummaryDisabled,
        dispatch(LARGE_OUTPUT_CELLS, FrontLevelsSampling::Native),
    )
    .unwrap();
    let FrontLevelsPlan::Twin { activation, variant } = plan else {
        panic!("ожидался близнец, получено {plan:?}");
    };
    assert_eq!(activation, SummaryActivation::DisabledInHeader);
    assert_eq!(variant.name(), "front_pass_native");
}

#[test]
fn overflow_guard_rejects_only_grids_where_a_zone_could_wrap_u32() {
    let plan_grid = |columns, rows| {
        plan_levels_summary(
            FrontLevelsProducer::FrontPass,
            FrontSummary::Collect(grid(columns, rows)),
            dispatch(LARGE_OUTPUT_CELLS, FrontLevelsSampling::Native),
        )
    };
    // Сетки продукта (4×4, 8×8, 16×16) и 2×2 далеки от предела: зона ≤ 995 тыс. ячеек × 4096 < 2^32.
    for side in [2, 4, 8, 16] {
        assert!(plan_grid(side, side).is_ok(), "{side}×{side} обязана проходить");
    }
    // 1×1: 3,98 млн ячеек × 4096 переполнили бы 32 бита — отдельный отказ с размерами в тексте.
    let error = plan_grid(1, 1).unwrap_err();
    let FrontLevelsSummaryError::GridTooCoarse {
        columns,
        rows,
        zone_cells,
        ..
    } = error
    else {
        panic!("ожидался GridTooCoarse, получено {error:?}");
    };
    assert_eq!((columns, rows), (1, 1));
    assert_eq!(zone_cells, 2304 * 1728);
}

#[test]
fn zero_sized_output_is_a_shape_error_not_a_panic() {
    let error = plan_levels_summary(
        FrontLevelsProducer::FrontPass,
        FrontSummary::Collect(grid(4, 4)),
        dispatch((0, 10), FrontLevelsSampling::Native),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            FrontLevelsSummaryError::Summary(SummaryError::InvalidShape { .. })
        ),
        "{error:?}"
    );
}

#[test]
fn workgroup_must_have_a_thread_for_every_field() {
    assert!(check_workgroup_fits_fields(32, 4).is_ok());
    assert!(check_workgroup_fits_fields(5, 1).is_ok(), "ровно по числу полей");
    let error = check_workgroup_fits_fields(2, 2).unwrap_err();
    assert!(
        matches!(
            error,
            FrontLevelsSummaryError::WorkgroupTooSmall { x: 2, y: 2, fields: 5 }
        ),
        "{error:?}"
    );
}

#[test]
fn gpu_failures_stay_distinguishable_from_invalid_requests() {
    let gpu = FrontLevelsSummaryError::Summary(SummaryError::Gpu(GpuError::InvalidState {
        what: "тест".to_owned(),
    }));
    assert!(gpu.into_gpu_error().is_ok());
    let request = FrontLevelsSummaryError::NotBuilt { hint: "тест" };
    assert!(matches!(
        request.into_gpu_error(),
        Err(FrontLevelsSummaryError::NotBuilt { .. })
    ));
}

#[test]
fn preview_sampling_maps_to_the_summary_sampling() {
    assert_eq!(
        FrontLevelsSampling::of_preview(PreviewSamplingMode::Native1x1),
        FrontLevelsSampling::Native
    );
}
