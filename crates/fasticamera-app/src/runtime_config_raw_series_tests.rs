//! Конфиг сборки REC: согласованность типа сборки, секции `raw_series` и чтения буфера процессором.

use super::*;

const CPU_READ: &str = r#""camera":{"android":{"raw_reader_cpu_access":"gpu_and_cpu_read"}}"#;
const SECTION: &str = r#""raw_series":{"directory":"/storage/emulated/0/Android/data/dev.fasticamera.rec/files"}"#;

fn config_json(build_type: &str, extra: &[&str]) -> String {
    let mut parts = vec![
        format!(r#""build_type":"{build_type}""#),
        r#""log_filter":"info""#.to_owned(),
    ];
    parts.extend(extra.iter().map(|part| (*part).to_owned()));
    format!("{{{}}}", parts.join(","))
}

fn refusal(json: &str) -> String {
    RuntimeConfig::from_json(json)
        .expect_err("конфиг должен быть отвергнут")
        .to_string()
}

#[test]
fn ordinary_builds_have_no_raw_series() {
    let config = RuntimeConfig::from_json(&config_json("release", &[])).expect("release");
    assert!(config.raw_series().is_none());
    assert_eq!(
        config.validation_mode(),
        gpu_vulkan::validation::ValidationMode::Disabled
    );
}

#[test]
fn section_outside_rec_is_refused_naming_the_section() {
    let message = refusal(&config_json("release", &[SECTION]));
    assert!(message.contains("raw_series"), "{message}");
}

#[test]
fn cpu_read_outside_rec_is_refused_naming_the_field() {
    let message = refusal(&config_json("debug", &[CPU_READ]));
    assert!(message.contains("raw_reader_cpu_access"), "{message}");
}

#[cfg(feature = "raw-series")]
mod with_feature {
    use super::*;

    #[test]
    fn rec_with_section_and_cpu_read_is_accepted_and_shows_the_recorder_rows() {
        let config = RuntimeConfig::from_json(&config_json("rec", &[CPU_READ, SECTION])).expect("REC");
        assert_eq!(config.build_type(), BuildType::Rec);
        let section = config.raw_series().expect("секция есть");
        assert!(section.directory.ends_with("files"));
        // Rust сам включает строку «Длина серии»: Kotlin про флаг страницы настроек не знает.
        assert_eq!(
            config.camera_screen().screen.settings_page.recorder_rows,
            camera_screen::RecorderRows::Shown
        );
        // REC — как release для validation слоя Vulkan.
        assert_eq!(
            config.validation_mode(),
            gpu_vulkan::validation::ValidationMode::Disabled
        );
    }

    #[test]
    fn ordinary_build_keeps_recorder_rows_hidden() {
        let config = RuntimeConfig::from_json(&config_json("release", &[])).expect("release");
        assert_eq!(
            config.camera_screen().screen.settings_page.recorder_rows,
            camera_screen::RecorderRows::Hidden
        );
    }

    #[test]
    fn rec_without_section_is_refused_naming_it() {
        let message = refusal(&config_json("rec", &[CPU_READ]));
        assert!(message.contains("raw_series"), "{message}");
    }

    #[test]
    fn rec_without_cpu_read_is_refused_naming_the_field() {
        let message = refusal(&config_json("rec", &[SECTION]));
        assert!(message.contains("raw_reader_cpu_access"), "{message}");
    }

    #[test]
    fn rec_with_relative_directory_is_refused_naming_the_field() {
        let message = refusal(&config_json(
            "rec",
            &[CPU_READ, r#""raw_series":{"directory":"files"}"#],
        ));
        assert!(message.contains("raw_series.directory"), "{message}");
    }

    #[test]
    fn rec_with_unknown_recorder_key_is_refused() {
        let json = config_json(
            "rec",
            &[
                CPU_READ,
                r#""raw_series":{"directory":"/x","recorder":{"queue_dept":3}}"#,
            ],
        );
        assert!(matches!(
            RuntimeConfig::from_json(&json),
            Err(ConfigError::Malformed(_))
        ));
    }
}

#[cfg(not(feature = "raw-series"))]
#[test]
fn rec_build_type_without_the_feature_is_refused_naming_the_feature() {
    let message = refusal(&config_json("rec", &[CPU_READ, SECTION]));
    assert!(message.contains("raw-series"), "{message}");
}
