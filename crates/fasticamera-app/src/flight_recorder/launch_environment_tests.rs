//! Подсекция `flight_recorder.environment`: умолчания равны прежним константам, переопределения доходят до
//! выборки питания, неверные значения отвергают запуск с именем поля.

use std::time::Duration;

use frame_journal::BeginOutcome;
use settings_contract::{DebugSettings, FlightRecorderSwitch};
use shell_contract::thermal::{ThermalHeadroom, ThermalReading, ThermalStatus};

use super::EnvironmentConfigError;
use crate::flight_recorder::environment::tests::GatedSource;
use crate::flight_recorder::launch::{FlightRecorderConfigError, FlightRecorderSection};
use crate::flight_recorder::service_wiring::FlightRecorder;
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, sample_start, test_identity};

const MONITOR_PERIOD: Duration = Duration::from_secs(2);

fn section(json: &str) -> FlightRecorderSection {
    serde_json::from_str(json).expect("JSON секции разобран")
}

#[test]
fn without_the_subsection_the_defaults_are_the_numbers_the_sampler_always_had() {
    let launch = section(r#"{"directory":"/d"}"#).validate().expect("секция верна");

    let settings = launch.environment().settings_for(MONITOR_PERIOD);

    assert_eq!(settings.mailbox_capacity, 8);
    assert_eq!(
        settings.max_cache_age,
        Duration::from_secs(6),
        "3 периода монитора по 2 с"
    );
    assert_eq!(settings.warn_every, 30);
}

#[test]
fn every_field_is_overridden_independently_and_the_cache_age_follows_the_monitor_period() {
    let launch = section(
        r#"{"directory":"/d","environment":{"mailbox_capacity":2,"cache_fresh_monitor_periods":5,
            "failure_log_every":7}}"#,
    )
    .validate()
    .expect("секция верна");

    let settings = launch.environment().settings_for(Duration::from_secs(4));

    assert_eq!(settings.mailbox_capacity, 2);
    assert_eq!(settings.max_cache_age, Duration::from_secs(20), "5 периодов по 4 с");
    assert_eq!(settings.warn_every, 7);

    let only_one = section(r#"{"directory":"/d","environment":{"failure_log_every":1}}"#)
        .validate()
        .expect("секция верна");
    let partial = only_one.environment().settings_for(MONITOR_PERIOD);
    assert_eq!(partial.warn_every, 1);
    assert_eq!(partial.mailbox_capacity, 8, "остальные поля — умолчания");
}

#[test]
fn zero_absurd_and_misspelled_values_reject_the_section_naming_the_field() {
    let bad_values = [
        ("mailbox_capacity", "0"),
        ("mailbox_capacity", "100000"),
        ("cache_fresh_monitor_periods", "0"),
        ("cache_fresh_monitor_periods", "100000"),
        ("failure_log_every", "0"),
        ("failure_log_every", "99999999999"),
    ];
    for (field, value) in bad_values {
        let error = section(&format!(r#"{{"environment":{{"{field}":{value}}}}}"#))
            .validate()
            .expect_err("значение вне пределов");
        let FlightRecorderConfigError::Environment(EnvironmentConfigError::OutOfRange { field: named, .. }) = &error
        else {
            panic!("{field}={value}: ждали ошибку границ, получили {error:?}");
        };
        assert_eq!(*named, field);
        assert!(
            error
                .to_string()
                .contains(&format!("flight_recorder.environment.{field}")),
            "{error}"
        );
    }
    let typo = serde_json::from_str::<FlightRecorderSection>(r#"{"environment":{"mailbox_cap":2}}"#);
    assert!(
        typo.is_err(),
        "опечатка в имени поля — отказ формы, а не молчаливое умолчание"
    );
}

#[test]
fn a_launch_override_reaches_the_sampler_through_the_real_recorder() {
    let directory = TempDirectory::new("env-config");
    let launch = section(&format!(
        r#"{{"directory":{:?},"launch_override":"on","environment":{{"mailbox_capacity":1}}}}"#,
        directory.path().to_string_lossy()
    ))
    .validate()
    .expect("секция верна");
    let recorder = FlightRecorder::start(&launch, test_identity());
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    let (source, started, gate) = GatedSource::new();
    assert!(link.attach_battery_source(source, MONITOR_PERIOD));
    let recording = link.recording_journal();
    let BeginOutcome::Started { path } = recording.begin(|_| sample_start("VID_1.mp4")) else {
        panic!("запись открылась");
    };
    let journal = link.thermal_journal();
    let reading = ThermalReading {
        status: ThermalStatus::Light,
        headroom: ThermalHeadroom::Unavailable,
    };

    // Журнал включён, поэтому поток чтения сразу застрял в прогреве кэша («зависший вызов системы»).
    started
        .recv_timeout(IDLE_TIMEOUT)
        .expect("поток чтения застрял в первом чтении");
    // Ящик на одно показание (из конфига; по умолчанию их было бы 8): одно встаёт в очередь, остальные теряются.
    for _ in 0..4 {
        journal.note_reading(None, &reading);
    }
    drop(gate);
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
    recording.end().expect("закрыт");

    let samples = crate::flight_recorder::test_support::read_journal(&path)
        .into_iter()
        .filter(|line| line["k"] == "power_sample")
        .count();
    assert_eq!(
        samples, 1,
        "в ящике на одно место уместилось 1 из 4 показаний; остальные 3 потеряны (по умолчанию дошли бы все 4)"
    );
}
