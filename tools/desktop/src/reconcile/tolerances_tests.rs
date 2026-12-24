//! Проверки разбора допусков и шаблонов полей.

use std::path::Path;

use super::*;

fn shipped() -> Tolerances {
    Tolerances::load(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("config")
            .join(TOLERANCES_FILE_NAME),
    )
    .expect("файл допусков репозитория читается")
}

#[test]
fn shipped_file_loads_and_orders_sum_rules_before_counter_rules() {
    let tolerances = shipped();
    let allow = |field: &str| tolerances.rule_for(field).map(|rule| rule.allow);
    assert_eq!(allow("shader_summary.zones.hot_px[]"), Some(Allowance::Absolute(0.0)));
    // Правило на целое называет контейнер и не достаётся элементам общего правила счётчиков.
    assert_eq!(
        allow("shader_summary.zones.luma_q1023_sum"),
        Some(Allowance::FrameSum {
            relative: 2.47e-3,
            rounding_tie_at: None
        })
    );
    assert_eq!(
        allow("shader_summary.zones.memory_cells"),
        Some(Allowance::FrameCells { share: 9.23e-3 })
    );
    assert_eq!(
        allow("shader_summary.zones.luma_change_q64_max"),
        Some(Allowance::Reference)
    );
    assert_eq!(
        allow("shader_summary.zones.fresh_luma_mix_q255_sum[]"),
        Some(Allowance::Absolute(0.0))
    );
    assert_eq!(allow("stab_frame.sensor_ns"), Some(Allowance::Ignore));
    // Вложенная метка не должна попасть под правило ключа: её переводят в часы сцены и сравнивают.
    assert_eq!(allow("ae_request.last_result.sensor_ns"), Some(Allowance::Exact));
    assert!(tolerances.is_scene_clock("ae_request.last_result.sensor_ns"));
    assert_eq!(allow("stab_input.memory.w[]"), Some(Allowance::Ignore));
    assert_eq!(allow("processing_params.changed[]"), Some(Allowance::Ignore));
    assert_eq!(allow("stab_input.memory_other"), None);
}

#[test]
fn unknown_key_and_empty_reason_are_refused() {
    let with = |rule: &str| {
        format!(
            r#"{{"float_absolute":{{"limit":1.0,"reason":"r"}},"required_systems":["tempo"],"listed_fields":1,"version_keys":{{}},"scene_clock":[],"rules":[{rule}],"model_rule":{{"dispute_f_window":4.0,"reason":"r","broken_phone_fit":{{"phone_revisions":["r"],"rss_ratio_floor":0.5,"explained_by":"r","reason":"r"}}}},"reference_frames":{{"mean_code":{{"limit":1.0,"reason":"r"}},"p999_code":{{"limit":8.0,"reason":"r"}},"detail_energy_ratio":{{"min":0.9,"max":1.1,"reason":"r"}}}}}}"#
        )
    };
    assert!(Tolerances::parse(&with(r#"{"field":"a.b","allow":"exact","reason":"r"}"#)).is_ok());
    assert!(Tolerances::parse(&with(r#"{"field":"a.b","allow":"exact","reason":"r","typo":1}"#)).is_err());
    assert!(Tolerances::parse(&with(r#"{"field":"a.b","allow":"exact","reason":" "}"#)).is_err());
    assert!(
        Tolerances::parse(&with(
            r#"{"field":"a.b","allow":"exact","reason":"r","explained_by":""}"#
        ))
        .is_err()
    );
}
