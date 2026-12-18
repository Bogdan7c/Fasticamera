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

// ---- Запись RAW-сцен: секция `raw_scene` конфига запуска (sim-04) ----------------------------------------------

#[test]
fn raw_scene_section_defaults_when_absent_and_overrides_field_by_field() {
    let absent = RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"debug"}"#).expect("конфиг верен");
    assert_eq!(absent.raw_scene(), &crate::scene_recording::RawSceneSection::default());

    let overridden = RuntimeConfig::from_json(
        r#"{"build_type":"debug","log_filter":"debug","raw_scene":{"directory":"/data/scenes","boundary_attempts":7,"recorder":{"queue_depth":12},"warm_up":{"min_ms":1500}}}"#,
    )
    .expect("конфиг верен");
    let section = overridden.raw_scene();
    assert_eq!(section.directory.as_deref(), Some(std::path::Path::new("/data/scenes")));
    assert_eq!(section.boundary_attempts, 7);
    assert_eq!(section.recorder.queue_depth.get(), 12);
    assert_eq!(section.warm_up.min_ms, 1_500, "минимум разгона взят из группы warm_up");
    assert_eq!(
        section.warm_up.denoise_margin_frames,
        crate::scene_recording::RawSceneSection::default()
            .warm_up
            .denoise_margin_frames,
        "запас остался умолчанием"
    );
    assert_eq!(
        section.recorder.scene_limit_bytes,
        crate::scene_recording::RawSceneSection::default()
            .recorder
            .scene_limit_bytes,
        "остальные поля рекордера остались умолчаниями"
    );
}

#[test]
fn raw_scene_section_rejects_typos_and_zero_values_naming_the_field() {
    let typo =
        RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"debug","raw_scene":{"boundary_atempts":3}}"#)
            .expect_err("опечатка");
    assert!(typo.to_string().contains("boundary_atempts"), "{typo}");

    let zero =
        RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"debug","raw_scene":{"boundary_attempts":0}}"#)
            .expect_err("ноль попыток");
    assert!(matches!(zero, ConfigError::RawScene(_)), "{zero}");
    assert!(zero.to_string().contains("boundary_attempts"), "{zero}");

    let recorder = RuntimeConfig::from_json(
        r#"{"build_type":"debug","log_filter":"debug","raw_scene":{"recorder":{"min_useful_ms":0,"queue_depth":0}}}"#,
    );
    assert!(recorder.is_err(), "неверный конфиг рекордера отвергает запуск");

    let zero_minimum =
        RuntimeConfig::from_json(r#"{"build_type":"debug","log_filter":"debug","raw_scene":{"warm_up":{"min_ms":0}}}"#)
            .expect_err("минимум разгона 0");
    assert!(matches!(zero_minimum, ConfigError::RawScene(_)), "{zero_minimum}");
    assert!(zero_minimum.to_string().contains("min_ms"), "{zero_minimum}");

    let computed_value = RuntimeConfig::from_json(
        r#"{"build_type":"debug","log_filter":"debug","raw_scene":{"recorder":{"warm_up_ms":1500}}}"#,
    )
    .expect_err("длину разгона больше не задают");
    let text = computed_value.to_string();
    assert!(
        text.contains("warm_up_ms") && text.contains("raw_scene.warm_up"),
        "{text}"
    );
}
