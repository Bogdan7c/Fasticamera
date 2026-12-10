//! Тесты секции `camera.video_stabilization`: параметры запуска `stab_budget_*` доходят до бюджетов
//! стабилизатора, а неверные значения отвергают запуск с именем поля.

use std::time::Duration;

use video_contract::{StabilizationMode, VideoFps};
use video_stabilization::StabilizationLatencyBudgets;

use super::*;
use crate::runtime_config::{ConfigError, RuntimeConfig};

/// JSON запуска с секцией бюджетов (как её собирает `NativeConfig.kt` из параметров `stab_budget_*`).
fn launch_json(latency_budgets: &str) -> String {
    format!(
        r#"{{"build_type":"release","log_filter":"info","camera":{{"video_stabilization":{{"latency_budgets":{latency_budgets}}}}}}}"#
    )
}

fn budgets_of(config: &RuntimeConfig) -> StabilizationLatencyBudgets {
    config
        .camera()
        .video_stabilization
        .latency_budgets()
        .expect("конфиг уже проверен")
}

#[test]
fn without_launch_extras_the_owner_defaults_apply() {
    let config = RuntimeConfig::from_json(r#"{"build_type":"release","log_filter":"info"}"#).expect("конфиг");
    assert_eq!(budgets_of(&config), StabilizationLatencyBudgets::DEFAULT);
    assert_eq!(
        VideoStabilizationConfig::default().latency_budgets(),
        Ok(StabilizationLatencyBudgets::DEFAULT)
    );
}

#[test]
fn launch_extras_set_each_budget_independently_and_change_the_depth() {
    // `-e stab_budget_standard_ms 133 -e stab_budget_action_ms 200`.
    let both =
        RuntimeConfig::from_json(&launch_json(r#"{"standard_ms":133,"action_and_horizon_ms":200}"#)).expect("конфиг");
    let budgets = budgets_of(&both);
    assert_eq!(budgets.standard(), Duration::from_millis(133));
    assert_eq!(budgets.action_and_horizon(), Duration::from_millis(200));
    assert_eq!(
        budgets.look_ahead_frames(StabilizationMode::Standard, VideoFps::Fps60),
        8
    );
    assert_eq!(
        budgets.look_ahead_frames(StabilizationMode::Horizon, VideoFps::Fps60),
        12
    );

    // Один параметр: второй бюджет остаётся умолчанием. Дробные миллисекунды допустимы.
    let only_standard = RuntimeConfig::from_json(&launch_json(r#"{"standard_ms":100.5}"#)).expect("конфиг");
    let budgets = budgets_of(&only_standard);
    assert_eq!(budgets.standard(), Duration::from_micros(100_500));
    assert_eq!(
        budgets.action_and_horizon(),
        StabilizationLatencyBudgets::DEFAULT.action_and_horizon()
    );
}

#[test]
fn a_budget_outside_the_limits_fails_the_start_and_names_the_field() {
    let cases = [
        (r#"{"action_and_horizon_ms":250}"#, ACTION_AND_HORIZON_FIELD, "250"),
        (r#"{"standard_ms":5}"#, STANDARD_FIELD, "5"),
        (r#"{"standard_ms":0}"#, STANDARD_FIELD, "0"),
        (r#"{"standard_ms":-67}"#, STANDARD_FIELD, "-67"),
        (r#"{"action_and_horizon_ms":1e300}"#, ACTION_AND_HORIZON_FIELD, "1"),
    ];
    for (section, field, shown_value) in cases {
        let error = RuntimeConfig::from_json(&launch_json(section)).expect_err("бюджет вне пределов");
        assert!(matches!(error, ConfigError::Camera(_)), "{section}: {error}");
        let message = error.to_string();
        assert!(message.contains(field), "{section}: в ошибке нет имени поля: {message}");
        assert!(
            message.contains(shown_value),
            "{section}: в ошибке нет значения: {message}"
        );
        assert!(message.contains("200.0"), "{section}: в ошибке нет предела: {message}");
    }
}

#[test]
fn a_non_numeric_budget_and_a_misspelled_field_fail_the_start_loudly() {
    // Kotlin кладёт нечисловое значение строкой как есть — Rust отвергает его, а не берёт умолчание.
    let not_a_number = RuntimeConfig::from_json(&launch_json(r#"{"standard_ms":"fast"}"#)).expect_err("бюджет строкой");
    assert!(matches!(not_a_number, ConfigError::Malformed(_)), "{not_a_number}");
    assert!(not_a_number.to_string().contains("fast"), "{not_a_number}");

    let misspelled = RuntimeConfig::from_json(&launch_json(r#"{"action_ms":200}"#)).expect_err("опечатка в поле");
    assert!(matches!(misspelled, ConfigError::Malformed(_)), "{misspelled}");
    assert!(misspelled.to_string().contains("action_ms"), "{misspelled}");
}
