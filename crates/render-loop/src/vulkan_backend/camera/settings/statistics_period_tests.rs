//! Период статистики кадра (FR39, настройка «Metering Rate») в настройках видоискателя: старт из конфига, команда
//! `SetStatisticsPeriod`, учёт «применено / уже так», сохранность соседних полей.

use super::*;

fn defaults() -> ViewfinderSettings {
    ViewfinderSettings::from_config(&ViewfinderConfig::default()).expect("конфиг по умолчанию корректен")
}

fn period(every_n_frames: u32) -> NonZeroU32 {
    NonZeroU32::new(every_n_frames).expect("период не нулевой")
}

#[test]
fn the_period_starts_from_the_config_section() {
    assert_eq!(
        defaults().statistics_period,
        period(4),
        "умолчание конфига — каждый 4-й кадр"
    );
    let mut config = ViewfinderConfig::default();
    config.auto_exposure.statistics_every_n_frames = 2;
    let settings = ViewfinderSettings::from_config(&config).expect("конфиг корректен");
    assert_eq!(settings.statistics_period, period(2));
}

#[test]
fn a_zero_period_in_the_config_is_refused_with_the_field_name() {
    let mut config = ViewfinderConfig::default();
    config.auto_exposure.statistics_every_n_frames = 0;
    let error = ViewfinderSettings::from_config(&config).expect_err("нулевой период — не конфиг");
    assert!(
        error
            .to_string()
            .contains("viewfinder.auto_exposure.statistics_every_n_frames"),
        "{error}"
    );
}

#[test]
fn set_statistics_period_applies_once_then_is_already_in_effect() {
    let mut settings = defaults();
    assert_eq!(
        settings.apply(ViewfinderCommand::SetStatisticsPeriod(period(1))),
        ViewfinderCommandOutcome::Applied
    );
    assert_eq!(settings.statistics_period, period(1));
    assert_eq!(
        settings.apply(ViewfinderCommand::SetStatisticsPeriod(period(1))),
        ViewfinderCommandOutcome::AlreadyInEffect,
        "повтор того же периода ничего не меняет"
    );
    assert_eq!(
        settings.apply(ViewfinderCommand::SetStatisticsPeriod(period(15))),
        ViewfinderCommandOutcome::Applied
    );
    assert_eq!(settings.statistics_period, period(15));
}

#[test]
fn set_statistics_period_touches_nothing_but_the_period() {
    let mut settings = defaults();
    settings.apply(ViewfinderCommand::SetDenoiseStrength(DenoiseStrength::Strong));
    let before = settings.clone();
    settings.apply(ViewfinderCommand::SetStatisticsPeriod(period(7)));
    assert_eq!(
        ViewfinderSettings {
            statistics_period: before.statistics_period,
            ..settings
        },
        before,
        "остальные настройки остались прежними"
    );
}
