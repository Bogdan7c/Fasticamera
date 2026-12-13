//! Тесты словаря сводок шумодава: без GPU. Главное — что CPU-словарь и шейдерные заголовки не разошлись (имена, порядок,
//! номера привязок, пределы) и что защита от переполнения срабатывает там, где сумма реально не поместилась бы.

use gpu_vulkan::shader_summary::{SummaryGrid, SummaryZoneMap};

use super::*;
use crate::fused::FusedDenoiser;
use crate::fused::denoise_summary::DenoiseSummaryError;

const HOT_HEADER: &str = include_str!("../../../shaders/fused_hot_summary.glsl");
const TEMPORAL_HEADER: &str = include_str!("../../../shaders/fused_temporal_summary.glsl");
const READOUT_HEADER: &str = include_str!("../../../shaders/fused_readout_summary.glsl");
const SPATIAL_HEADER: &str = include_str!("../../../shaders/fused_spatial_summary.glsl");

/// Шейдерный заголовок, префикс констант полей и обёртка-близнец (`#define SHADER_SUMMARY_BINDING`) стадии.
fn shader_sources(stage: DenoiseSummaryStage) -> (&'static str, &'static str, &'static [&'static str]) {
    match stage {
        DenoiseSummaryStage::Hot => (
            HOT_HEADER,
            "FHP_SUMMARY_",
            &[
                include_str!("../../../shaders/fused_hot_detect_summary.comp"),
                include_str!("../../../shaders/fused_hot_detect_f16_summary.comp"),
            ],
        ),
        DenoiseSummaryStage::Temporal => (
            TEMPORAL_HEADER,
            "TSUM_",
            &[include_str!("../../../shaders/fused_anchor_update_summary.comp")],
        ),
        DenoiseSummaryStage::Readout => (
            READOUT_HEADER,
            "RSUM_",
            &[include_str!(
                "../../../shaders/fused_output_temporal_only_cell_summary.comp"
            )],
        ),
        DenoiseSummaryStage::Spatial => (
            SPATIAL_HEADER,
            "SSUM_",
            &[
                include_str!("../../../shaders/fused_spatial_bilateral_cell_summary.comp"),
                include_str!("../../../shaders/fused_spatial_bilateral3x3_cell_summary.comp"),
                include_str!("../../../shaders/fused_spatial_chroma_half_cell_summary.comp"),
                include_str!("../../../shaders/fused_spatial_chroma_half3x3_cell_summary.comp"),
            ],
        ),
    }
}

#[test]
fn every_stage_has_at_most_twelve_valid_fields_with_suffix_convention_names() {
    for stage in DenoiseSummaryStage::ALL {
        let fields = stage.fields().expect("словарь стадии обязан быть корректным");
        assert!(fields.len() <= 12, "{stage:?}: {} полей", fields.len());
        for name in stage.field_names() {
            let q_sum = name.split('_').rev().nth(1).is_some_and(|part| {
                part.starts_with('q') && part[1..].chars().all(|digit| digit.is_ascii_digit()) && part.len() > 1
            }) && name.ends_with("_sum");
            let conventional = name.ends_with("_cells")
                || name.ends_with("_px")
                || q_sum
                || name.ends_with("_max")
                || name.ends_with("_min");
            assert!(conventional, "{stage:?}: имя {name:?} вне соглашения суффиксов");
        }
    }
    assert_eq!(DENOISE_HOT_SUMMARY_FIELD_NAMES.len(), 9);
    assert_eq!(DENOISE_TEMPORAL_SUMMARY_FIELD_NAMES.len(), 11);
    assert_eq!(DENOISE_READOUT_SUMMARY_FIELD_NAMES.len(), 9);
    assert_eq!(DENOISE_SPATIAL_SUMMARY_FIELD_NAMES.len(), 11);
}

#[test]
fn only_the_max_suffixed_fields_accumulate_by_maximum_and_mask_matches_the_shader_wrappers() {
    for stage in DenoiseSummaryStage::ALL {
        let fields = stage.fields().unwrap();
        for (index, name) in stage.field_names().iter().enumerate() {
            assert_eq!(
                fields.kind(index).accumulates_by_maximum(),
                name.ends_with("_max"),
                "{stage:?}: поле {name}"
            );
        }
    }
    // Маска шейдера у `denoise_spatial` (поля 9 и 10) совпадает с маской Rust.
    let mask = DenoiseSummaryStage::Spatial.fields().unwrap().max_field_mask();
    assert_eq!(mask, 0x600);
    for wrapper in shader_sources(DenoiseSummaryStage::Spatial).2 {
        assert!(
            wrapper.contains("#define SHADER_SUMMARY_MAX_FIELD_MASK 0x600u"),
            "{wrapper}"
        );
    }
    for stage in [
        DenoiseSummaryStage::Hot,
        DenoiseSummaryStage::Temporal,
        DenoiseSummaryStage::Readout,
    ] {
        assert_eq!(
            stage.fields().unwrap().max_field_mask(),
            0,
            "{stage:?}: все поля — суммы"
        );
    }
}

#[test]
fn shader_headers_and_wrappers_agree_with_the_cpu_vocabulary() {
    for stage in DenoiseSummaryStage::ALL {
        let (header, prefix, wrappers) = shader_sources(stage);
        // Каждое поле: `const uint <PREFIX><ИМЯ> = <номер>u;` с тем же номером, что у CPU.
        for (index, name) in stage.field_names().iter().enumerate() {
            let line = format!("const uint {prefix}{} = {index}u;", name.to_uppercase());
            assert!(header.contains(&line), "{stage:?}: в заголовке нет «{line}»");
        }
        assert!(
            header.contains(&format!("#if SHADER_SUMMARY_FIELDS != {}", stage.field_names().len())),
            "{stage:?}: число полей в заголовке"
        );
        for wrapper in wrappers {
            assert!(
                wrapper.contains(&format!("#define SHADER_SUMMARY_BINDING {}\n", stage.summary_binding())),
                "{stage:?}: номер привязки сводки в обёртке"
            );
            assert!(
                wrapper.contains(&format!(
                    "#define SHADER_SUMMARY_FIELDS {}\n",
                    stage.field_names().len()
                )),
                "{stage:?}: число полей в обёртке"
            );
        }
    }
}

#[test]
fn shader_caps_and_scales_match_the_rust_constants_used_for_the_overflow_budget() {
    assert!(TEMPORAL_HEADER.contains(&format!(
        "const float TSUM_ACCEPTED_D2_CAP = {TEMPORAL_ACCEPTED_D2_CAP}.0;"
    )));
    assert!(TEMPORAL_HEADER.contains(&format!("const float TSUM_D2_SCALE = {TEMPORAL_ACCEPTED_D2_SCALE}.0;")));
    assert!(SPATIAL_HEADER.contains(&format!("const float SSUM_CHANGE_CAP = {SPATIAL_CHANGE_CAP_SIGMA}.0;")));
    assert!(SPATIAL_HEADER.contains(&format!("const float SSUM_SCALE_CAP = {SPATIAL_CHANGE_CAP_SIGMA}.0;")));
    assert!(SPATIAL_HEADER.contains(&format!(
        "const float SSUM_FIXED_POINT = {SPATIAL_FIXED_POINT_SCALE}.0;"
    )));
    // Вклад одной ячейки: d2 и изменение ограничены 16 при шаге 1/64; число кадров ≤ 64 при шаге 1/2.
    assert_eq!(DenoiseSummaryStage::Temporal.max_cell_contribution(), 16 * 64);
    assert_eq!(DenoiseSummaryStage::Spatial.max_cell_contribution(), 16 * 64);
    assert_eq!(DenoiseSummaryStage::Readout.max_cell_contribution(), 128);
    assert_eq!(DenoiseSummaryStage::Hot.max_cell_contribution(), 4);
}

#[test]
fn group_threads_cover_the_fields_and_the_temporal_zone_group_is_the_output_tile() {
    for stage in DenoiseSummaryStage::ALL {
        assert!(
            stage.group_invocations() as usize >= stage.field_names().len(),
            "{stage:?}: поле i сбрасывает нить i"
        );
    }
    let temporal = DenoiseSummaryStage::Temporal;
    // 256 нитей группы, а выход — плитка 14×14: гало ничего не вносит.
    assert_eq!(temporal.group_invocations(), 256);
    assert_eq!(
        (temporal.group_extent().width, temporal.group_extent().height),
        (14, 14)
    );
    let shape = stage_dispatch_shape(temporal, (1920, 1080)).unwrap();
    assert_eq!(shape.group_count().x, 1920_u32.div_ceil(14));
    assert_eq!(shape.group_count().y, 1080_u32.div_ceil(14));
}

#[test]
fn full_4k_frame_fits_u32_at_the_coarsest_grid_for_every_stage_but_a_16_megacell_frame_does_not() {
    let one_zone = SummaryGrid::square(1).unwrap();
    for stage in DenoiseSummaryStage::ALL {
        let shape = stage_dispatch_shape(stage, (1920, 1080)).unwrap();
        let map = SummaryZoneMap::new(one_zone, shape);
        assert_eq!(map.max_zone_units(), 1920 * 1080);
        assert_eq!(
            zone_sum_overflow(stage, &map),
            None,
            "{stage:?}: 4K 1×1 помещается в u32"
        );
    }
    FusedDenoiser::check_denoise_summary_grid(one_zone, (1920, 1080)).unwrap();
    // 4096×4096 ячеек (16 млн): вклад до 1024 на ячейку уже не помещается.
    let huge = (4096, 4096);
    let error = FusedDenoiser::check_denoise_summary_grid(one_zone, huge).unwrap_err();
    assert!(
        matches!(
            error,
            DenoiseSummaryError::GridTooCoarse {
                stage: DenoiseSummaryStage::Temporal,
                ..
            }
        ),
        "{error:?}: первой отвергает стадия с большим вкладом"
    );
    // Сетка 32×32 делит зону на 1024 части: тот же кадр проходит.
    FusedDenoiser::check_denoise_summary_grid(SummaryGrid::square(32).unwrap(), huge).unwrap();
    // `denoise_hot` с вкладом 4 не переполняется даже на таком кадре в одной зоне.
    let shape = stage_dispatch_shape(DenoiseSummaryStage::Hot, huge).unwrap();
    assert_eq!(
        zone_sum_overflow(DenoiseSummaryStage::Hot, &SummaryZoneMap::new(one_zone, shape)),
        None
    );
}
