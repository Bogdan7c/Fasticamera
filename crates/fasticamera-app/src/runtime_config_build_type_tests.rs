//! Тип сборки в конфиге: сборки `rec` больше нет (FR88), конфиг от неё отвергается, обычные сборки не меняются.

use super::*;

fn config_json(build_type: &str, extra: &[&str]) -> String {
    let mut parts = vec![
        format!(r#""build_type":"{build_type}""#),
        r#""log_filter":"info""#.to_owned(),
    ];
    parts.extend(extra.iter().map(|part| (*part).to_owned()));
    format!("{{{}}}", parts.join(","))
}

#[test]
fn release_and_debug_builds_are_accepted_with_their_validation_mode() {
    let release = RuntimeConfig::from_json(&config_json("release", &[])).expect("release");
    assert_eq!(release.build_type(), BuildType::Release);
    assert_eq!(
        release.validation_mode(),
        gpu_vulkan::validation::ValidationMode::Disabled
    );
    let debug = RuntimeConfig::from_json(&config_json("debug", &[])).expect("debug");
    assert_eq!(debug.build_type(), BuildType::Debug);
    assert_ne!(
        debug.validation_mode(),
        gpu_vulkan::validation::ValidationMode::Disabled
    );
}

#[test]
fn rec_build_type_is_refused_as_an_unknown_variant() {
    // Старый APK или скрипт, всё ещё присылающий `rec`, получает явный отказ с названием значения, а не тихую
    // подмену другим типом сборки.
    let error = RuntimeConfig::from_json(&config_json("rec", &[])).expect_err("`rec` больше не тип сборки");
    assert!(matches!(error, ConfigError::Malformed(_)), "{error}");
    assert!(error.to_string().contains("rec"), "{error}");
}

#[test]
fn raw_series_section_of_the_old_rec_build_is_refused() {
    // Секции `raw_series` в конфиге больше нет: настройки записи сцены живут в других местах (sim-04).
    let section = r#""raw_series":{"directory":"/storage/emulated/0/Android/data/x/files"}"#;
    let error = RuntimeConfig::from_json(&config_json("release", &[section])).expect_err("секция снята");
    assert!(matches!(error, ConfigError::Malformed(_)), "{error}");
    assert!(error.to_string().contains("raw_series"), "{error}");
}
