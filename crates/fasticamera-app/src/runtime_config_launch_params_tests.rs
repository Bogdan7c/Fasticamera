//! Параметры запуска сессии 11a в том виде, в каком их собирает Kotlin (`NativeConfig.toJson`): план `video_budget`,
//! переключатели A/B `render.video_path_ab` и `render.present_target.late_latch`. Проверяем весь путь «JSON из
//! Kotlin → `RuntimeConfig::from_json` → проверенные значения»: опечатка или недопустимое значение отвергает запуск.

use render_loop::config::{EncoderImageCount, LateLatchMode};

use super::{ConfigError, RuntimeConfig};
use crate::video_budget_config::{
    BudgetAcceptance, BudgetAction, BudgetColor, BudgetFps, BudgetResolution, BudgetStabilization, VideoBudgetPlan,
};

/// Конфиг с планом бюджета: именно так Kotlin кладёт `video_budget_plan` в `camera.scenarios.video_budget`.
fn with_budget_plan(plan: &str) -> String {
    format!(r#"{{"build_type":"debug","log_filter":"info","camera":{{"scenarios":{{"video_budget":{plan}}}}}}}"#)
}

/// Конфиг с секцией `render` (как её собирает Kotlin из `video_path_ab` и `late_latch`).
fn with_render(render: &str) -> String {
    format!(r#"{{"build_type":"debug","log_filter":"info","render":{render}}}"#)
}

fn budget_plan_of(plan: &str) -> VideoBudgetPlan {
    RuntimeConfig::from_json(&with_budget_plan(plan))
        .expect("план принят")
        .camera()
        .scenarios
        .video_budget
        .clone()
}

#[test]
fn without_a_plan_the_default_is_4k60_sdr_standard_for_a_minute_measure_only() {
    let config = RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"info"}"#).expect("конфиг");
    let plan = &config.camera().scenarios.video_budget;
    assert_eq!(
        (plan.resolution, plan.fps, plan.color, plan.stabilization),
        (
            BudgetResolution::Uhd4K,
            BudgetFps::Fps60,
            BudgetColor::Sdr,
            BudgetStabilization::Standard
        )
    );
    assert_eq!(
        (plan.duration_ms, plan.acceptance),
        (60_000, BudgetAcceptance::MeasureOnly)
    );
    assert!(plan.actions.is_empty() && plan.gpu_work_suppression.is_empty());
}

#[test]
fn command_a_4k60_sdr_without_stabilization_for_a_minute() {
    let plan =
        budget_plan_of(r#"{"resolution":"4k","fps":60,"color":"sdr","stabilization":"off","duration_ms":60000}"#);
    assert_eq!(plan.stabilization, BudgetStabilization::Off);
    assert_eq!(plan.duration_ms, 60_000);
    assert!(plan.actions.is_empty());
}

#[test]
fn command_b_standard_with_pause_still_and_zoom() {
    let plan = budget_plan_of(
        r#"{"resolution":"4k","fps":60,"color":"sdr","stabilization":"standard","duration_ms":60000,
            "actions":["pause_resume","still","zoom"]}"#,
    );
    assert_eq!(plan.stabilization, BudgetStabilization::Standard);
    assert_eq!(
        plan.actions,
        vec![BudgetAction::PauseResume, BudgetAction::Still, BudgetAction::Zoom]
    );
}

#[test]
fn command_c_suppresses_ui_drawing_and_scopes_for_the_ab_run() {
    let plan = budget_plan_of(
        r#"{"stabilization":"off","gpu_work_suppression":["ui_overlay_drawing","color_scopes"],
            "acceptance":"enforce"}"#,
    );
    assert_eq!(plan.gpu_work_suppression.len(), 2);
    assert_eq!(plan.acceptance, BudgetAcceptance::Enforce);
}

#[test]
fn a_typo_or_an_impossible_plan_rejects_the_whole_config_naming_the_field() {
    for (label, plan, field) in [
        ("опечатка в поле", r#"{"stabilisation":"off"}"#, "stabilisation"),
        ("неизвестное разрешение", r#"{"resolution":"8k"}"#, "8k"),
        ("слишком короткая запись", r#"{"duration_ms":500}"#, "duration_ms"),
        (
            "зеркало в приостановленном экране",
            r#"{"camera_screen":"suspended"}"#,
            "camera_screen",
        ),
    ] {
        let error = RuntimeConfig::from_json(&with_budget_plan(plan)).expect_err(label);
        assert!(error.to_string().contains(field), "{label}: {error}");
    }
}

#[test]
fn a_full_video_path_ab_object_from_the_script_header_is_read_by_name() {
    let config = RuntimeConfig::from_json(&with_render(
        r#"{"video_path_ab":{"encoder_image_count":{"surface_minimum_plus":{"extra":1}},
            "initial_gpu_work_suppression":["ui_overlay_drawing"]}}"#,
    ))
    .expect("конфиг");
    let switches = &config.render().video_path_ab;
    assert_eq!(
        switches.encoder_image_count,
        EncoderImageCount::SurfaceMinimumPlus { extra: 1 }
    );
    assert_eq!(switches.initial_gpu_work_suppression.len(), 1);
}

#[test]
fn the_other_form_of_encoder_image_count_from_the_script_header_is_read_too() {
    let config = RuntimeConfig::from_json(&with_render(
        r#"{"video_path_ab":{"encoder_image_count":{"at_least":{"count":7}}}}"#,
    ))
    .expect("конфиг");
    assert_eq!(
        config.render().video_path_ab.encoder_image_count,
        EncoderImageCount::AtLeast { count: 7 }
    );
}

#[test]
fn the_screen_present_switch_from_the_script_header_is_read_by_name_and_defaults_to_after_gpu_done() {
    use render_loop::config::DisplayPresentTiming;

    let immediate = RuntimeConfig::from_json(&with_render(
        r#"{"video_path_ab":{"display_present":"immediately_after_submit"}}"#,
    ))
    .expect("конфиг");
    assert_eq!(
        immediate.render().video_path_ab.display_present,
        DisplayPresentTiming::ImmediatelyAfterSubmit
    );
    let untouched = RuntimeConfig::from_json(&with_render(r#"{"video_path_ab":{}}"#)).expect("конфиг");
    assert_eq!(
        untouched.render().video_path_ab.display_present,
        DisplayPresentTiming::AfterGpuDone
    );
}

#[test]
fn late_latch_alone_changes_only_that_field_of_the_present_target() {
    let config = RuntimeConfig::from_json(&with_render(
        r#"{"present_target":{"late_latch":"before_camera_poll"}}"#,
    ))
    .expect("конфиг");
    assert_eq!(
        config.render().present_target.late_latch,
        LateLatchMode::BeforeCameraPoll
    );
    let defaults = RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"info"}"#).expect("конфиг");
    assert_eq!(
        config.render().present_target.policy,
        defaults.render().present_target.policy,
        "остальные поля present_target остались по умолчанию"
    );
}

#[test]
fn a_misspelled_ab_key_or_late_latch_value_rejects_the_whole_config() {
    for (label, render) in [
        (
            "опечатка в video_path_ab",
            r#"{"video_path_ab":{"encoder_image_cnt":"x"}}"#,
        ),
        (
            "удалённый переключатель video_path_ab",
            r#"{"video_path_ab":{"step_budget":"unlimited"}}"#,
        ),
        (
            "неизвестное значение late_latch",
            r#"{"present_target":{"late_latch":"always"}}"#,
        ),
    ] {
        let error = RuntimeConfig::from_json(&with_render(render)).expect_err(label);
        assert!(
            matches!(error, ConfigError::Malformed(_) | ConfigError::Render(_)),
            "{label}: {error}"
        );
    }
}
