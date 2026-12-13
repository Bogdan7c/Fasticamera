//! Секция `flight_recorder` конфига нативной части: JSON в форме, которую собирает Kotlin (`NativeConfig.toJson`),
//! разбирается; неверные значения отвергают запуск с именем поля.

use super::{ConfigError, RuntimeConfig};
use crate::flight_recorder::LaunchOverride;

fn with_section(section: &str) -> String {
    format!(r#"{{"build_type":"release","log_filter":"info","flight_recorder":{section}}}"#)
}

#[test]
fn a_config_without_the_section_has_no_directory_so_the_journal_is_unavailable() {
    let config = RuntimeConfig::from_json(r#"{"build_type":"release","log_filter":"info"}"#).expect("конфиг");
    assert_eq!(config.flight_recorder().directory(), None);
    assert_eq!(config.flight_recorder().launch_override(), None);
}

#[test]
fn the_json_kotlin_builds_for_every_build_gives_the_directory() {
    let config = RuntimeConfig::from_json(&with_section(
        r#"{"directory":"/storage/emulated/0/Android/data/dev.fasticamera/files/flight-recorder"}"#,
    ))
    .expect("конфиг");
    assert_eq!(
        config
            .flight_recorder()
            .directory()
            .map(|path| path.to_string_lossy().into_owned()),
        Some("/storage/emulated/0/Android/data/dev.fasticamera/files/flight-recorder".to_owned())
    );
    assert_eq!(
        config.flight_recorder().launch_override(),
        None,
        "без параметра запуска решает настройка"
    );
}

#[test]
fn the_launch_extra_turns_into_the_override_for_this_launch() {
    for (extra, expected) in [("on", LaunchOverride::On), ("off", LaunchOverride::Off)] {
        let config = RuntimeConfig::from_json(&with_section(&format!(
            r#"{{"directory":"/d","launch_override":"{extra}"}}"#
        )))
        .expect("конфиг");
        assert_eq!(config.flight_recorder().launch_override(), Some(expected));
    }
}

#[test]
fn a_bad_value_rejects_the_whole_config_and_names_the_field() {
    let error = RuntimeConfig::from_json(&with_section(r#"{"launch_override":"maybe"}"#)).expect_err("override");
    assert!(matches!(error, ConfigError::FlightRecorder(_)), "{error}");
    assert!(error.to_string().contains("flight_recorder.launch_override"), "{error}");

    let error =
        RuntimeConfig::from_json(&with_section(r#"{"directory":"/d","queue_capacity":0}"#)).expect_err("очередь");
    assert!(matches!(error, ConfigError::FlightRecorder(_)), "{error}");
    assert!(error.to_string().contains("queue_capacity"), "{error}");

    let error = RuntimeConfig::from_json(&with_section(r#"{"directry":"/d"}"#)).expect_err("опечатка");
    assert!(matches!(error, ConfigError::Malformed(_)), "{error}");
    assert!(error.to_string().contains("directry"), "{error}");
}

#[test]
fn the_launch_extras_for_layers_and_grid_reach_the_launch_state() {
    // Форма, которую строит `NativeConfig.toJson()` при `-e flight_recorder_layers ...` и `-e flight_recorder_grid ...`.
    let config = RuntimeConfig::from_json(&with_section(
        r#"{"directory":"/d","launch_override":"on","layers":"all","summary_grid_side":16}"#,
    ))
    .expect("конфиг");
    let desired = config
        .flight_recorder()
        .desired_for(settings_contract::DebugSettings::default());

    assert!(desired.enabled);
    assert_eq!(desired.layers, frame_journal::LayerSet::all());
    assert_eq!(desired.summary_grid.columns().get(), 16);
}

#[test]
fn a_page_grid_choice_above_the_journal_limit_rejects_the_whole_config() {
    // Страница предлагает 16×16 и 32×32 (умолчание), а предел журнала урезан до 8: владелец выбрал бы то, чего не будет.
    let error = RuntimeConfig::from_json(&with_section(r#"{"directory":"/d","summary_grid_max_side":8}"#))
        .expect_err("выбор страницы шире предела журнала");
    assert!(matches!(error, ConfigError::FlightRecorder(_)), "{error}");
    let message = error.to_string();
    assert!(message.contains("summary_grid_choices"), "{message}");
    assert!(message.contains("summary_grid_max_side"), "{message}");

    // Страница без 16×16 и 32×32 с тем же пределом журнала — конфиг принят.
    let json = format!(
        r#"{{"build_type":"release","log_filter":"info","camera_screen":{{"screen":{{"settings_page":{{"summary_grid_choices":[4,8]}}}}}},"flight_recorder":{}}}"#,
        r#"{"directory":"/d","summary_grid_max_side":8}"#
    );
    RuntimeConfig::from_json(&json).expect("выбор 4 и 8 влезает в предел 8");
}

#[test]
fn the_default_page_offers_32_and_the_default_journal_limit_accepts_it_but_a_limit_of_16_does_not() {
    let config = RuntimeConfig::from_json(&with_section(r#"{"directory":"/d"}"#)).expect("умолчания согласованы");
    assert_eq!(
        config.camera_screen().screen.settings_page.summary_grid_choices,
        [4, 8, 16, 32],
        "страница предлагает четыре сетки"
    );
    assert_eq!(config.flight_recorder().journal_config().summary_grid_max_side, 32);

    let error = RuntimeConfig::from_json(&with_section(r#"{"directory":"/d","summary_grid_max_side":16}"#))
        .expect_err("страница предлагает 32, а журнал урезан до 16");
    let message = error.to_string();
    assert!(message.contains("32"), "ошибка называет лишнюю сторону: {message}");
    assert!(message.contains("summary_grid_max_side = 16"), "{message}");
}

#[test]
fn the_environment_subsection_of_the_launch_config_reaches_the_sampler_settings_and_a_zero_is_rejected() {
    let config = RuntimeConfig::from_json(&with_section(
        r#"{"directory":"/d","environment":{"mailbox_capacity":3,"failure_log_every":5}}"#,
    ))
    .expect("конфиг");
    let settings = config
        .flight_recorder()
        .environment()
        .settings_for(std::time::Duration::from_secs(2));
    assert_eq!((settings.mailbox_capacity, settings.warn_every), (3, 5));

    let error = RuntimeConfig::from_json(&with_section(
        r#"{"directory":"/d","environment":{"mailbox_capacity":0}}"#,
    ))
    .expect_err("ящик на ноль мест");
    assert!(matches!(error, ConfigError::FlightRecorder(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("flight_recorder.environment.mailbox_capacity"),
        "{error}"
    );
}
