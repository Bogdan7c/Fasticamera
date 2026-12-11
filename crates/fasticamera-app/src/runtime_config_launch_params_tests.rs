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
fn the_performance_hint_switch_from_the_script_header_is_read_and_out_of_range_fractions_reject_the_launch() {
    use render_loop::config::{VideoPerformanceHint, VideoStepTargetFraction};

    let hinted = RuntimeConfig::from_json(&with_render(
        r#"{"video_path_ab":{"performance_hint":{"video_step":{"target_fraction":0.63}}}}"#,
    ))
    .expect("конфиг");
    assert_eq!(
        hinted.render().video_path_ab.performance_hint,
        VideoPerformanceHint::VideoStep {
            target_fraction: VideoStepTargetFraction::new(0.63).expect("доля")
        }
    );
    let off =
        RuntimeConfig::from_json(&with_render(r#"{"video_path_ab":{"performance_hint":"off"}}"#)).expect("конфиг");
    assert_eq!(off.render().video_path_ab.performance_hint, VideoPerformanceHint::Off);
    let untouched = RuntimeConfig::from_json(&with_render(r#"{"video_path_ab":{}}"#)).expect("конфиг");
    assert_eq!(
        untouched.render().video_path_ab.performance_hint,
        VideoPerformanceHint::Off,
        "без поля подсказки нет: продукт не меняется"
    );
    for bad in [
        r#"{"video_step":{"target_fraction":0.29}}"#,
        r#"{"video_step":{"target_fraction":1.01}}"#,
        r#""on""#,
    ] {
        let render = format!(r#"{{"video_path_ab":{{"performance_hint":{bad}}}}}"#);
        assert!(RuntimeConfig::from_json(&with_render(&render)).is_err(), "{bad}");
    }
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

/// Конфиг с секцией `shell` (как её собирает Kotlin из `encoder_operating_rate_percent`).
fn with_shell(shell: &str) -> String {
    format!(r#"{{"build_type":"debug","log_filter":"info","shell":{shell}}}"#)
}

#[test]
fn the_encoder_operating_rate_percent_from_kotlin_reaches_the_validated_shell_config() {
    // Kotlin кладёт число (`numberOrRaw`); в JSON целое приходит без дробной части.
    let config = RuntimeConfig::from_json(&with_shell(r#"{"encoder_operating_rate_percent":150}"#)).expect("конфиг");
    let rate = config.validated_shell().encoder_operating_rate;
    assert_eq!(rate.percent(), 150);
    assert_eq!(
        rate.operating_rate_for(60),
        90,
        "4K60 с запасом 150% просит у кодера 90 к/с"
    );

    let defaults = RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"info"}"#).expect("конфиг");
    assert_eq!(
        defaults.validated_shell().encoder_operating_rate,
        android_shell::encoder_operating_rate::EncoderOperatingRate::MatchesFrameRate,
        "без параметра запуска рабочая частота равна частоте файла"
    );
}

#[test]
fn an_encoder_operating_rate_outside_the_range_or_not_a_number_rejects_the_whole_config() {
    for (label, shell) in [
        ("ниже диапазона", r#"{"encoder_operating_rate_percent":99}"#),
        ("выше диапазона", r#"{"encoder_operating_rate_percent":401}"#),
        ("нуль", r#"{"encoder_operating_rate_percent":0}"#),
        ("строка вместо числа", r#"{"encoder_operating_rate_percent":"abc"}"#),
        ("дробное", r#"{"encoder_operating_rate_percent":150.5}"#),
    ] {
        let error = RuntimeConfig::from_json(&with_shell(shell)).expect_err(label);
        assert!(
            matches!(error, ConfigError::Shell(_) | ConfigError::Malformed(_)),
            "{label}: {error}"
        );
    }
    // Число вне диапазона отвергает проверка оболочки, и её ошибка называет поле и границы.
    let error = RuntimeConfig::from_json(&with_shell(r#"{"encoder_operating_rate_percent":450}"#))
        .expect_err("450 вне диапазона");
    assert!(matches!(error, ConfigError::Shell(_)), "{error}");
    let message = error.to_string();
    assert!(
        message.contains("encoder_operating_rate_percent") && message.contains("450") && message.contains("400"),
        "{message}"
    );
}

#[test]
fn the_encoder_switches_from_kotlin_reach_the_validated_shell_config_next_to_each_other() {
    // Все три параметра кодера лежат в одной секции `shell`: одно не затирает другое.
    let config = RuntimeConfig::from_json(&with_shell(
        r#"{"encoder_operating_rate_percent":200,"encoder_max_b_frames":0,"encoder_muxer_write":"decoupled"}"#,
    ))
    .expect("конфиг");
    let shell = config.validated_shell();
    assert_eq!(shell.encoder_operating_rate.percent(), 200);
    assert_eq!(
        shell.encoder_experiment.max_b_frames.requested_limit(),
        Some(0),
        "ноль B-кадров — явный запрет"
    );
    assert_eq!(
        shell.encoder_experiment.muxer_write,
        android_shell::encoder_experiment::EncoderMuxerWrite::Decoupled
    );

    let defaults = RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"info"}"#).expect("конфиг");
    assert_eq!(
        defaults.validated_shell().encoder_experiment,
        android_shell::encoder_experiment::EncoderExperiment::default(),
        "без параметров запуска кодер настраивается как всегда"
    );
}

#[test]
fn a_bad_encoder_switch_rejects_the_whole_config_naming_the_field() {
    for (label, shell) in [
        ("B-кадров больше предела", r#"{"encoder_max_b_frames":5}"#),
        ("отрицательное число B-кадров", r#"{"encoder_max_b_frames":-1}"#),
        ("строка вместо числа", r#"{"encoder_max_b_frames":"abc"}"#),
        ("неизвестный режим записи", r#"{"encoder_muxer_write":"threaded"}"#),
        ("режим записи числом", r#"{"encoder_muxer_write":1}"#),
    ] {
        let error = RuntimeConfig::from_json(&with_shell(shell)).expect_err(label);
        assert!(
            matches!(error, ConfigError::Shell(_) | ConfigError::Malformed(_)),
            "{label}: {error}"
        );
    }
    let error =
        RuntimeConfig::from_json(&with_shell(r#"{"encoder_max_b_frames":9}"#)).expect_err("9 B-кадров вне предела");
    assert!(
        error.to_string().contains("encoder_max_b_frames") && error.to_string().contains('9'),
        "{error}"
    );
}
