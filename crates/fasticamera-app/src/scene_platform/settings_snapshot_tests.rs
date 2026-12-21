//! Тесты снимка настроек сцены: он берётся у владельца значений, закрепы применены, читатель разворачивает его
//! обратно в те же настройки.

use app_config::{LaunchPins, LegacyWhiteSource, SettingsStore, SnapshotOrigin, StoreConfig, unfold_settings_snapshot};
use settings_contract::{MeteringPeriod, SettingChange};

use super::*;
use crate::flight_recorder::test_support::TempDirectory;
use crate::input_journal::EffectiveSettings;

fn period(value: u8) -> MeteringPeriod {
    MeteringPeriod::try_from(value).expect("допустимая частота замера")
}

fn store_with(directory: &TempDirectory, pins: LaunchPins) -> SettingsStore {
    let config = StoreConfig {
        min_write_interval_ms: 0,
        launch_pins: pins,
        ..StoreConfig::default()
    };
    SettingsStore::open(directory.path(), &config, LegacyWhiteSource::UnavailableThisRun)
        .expect("конфиг верен")
        .store
}

#[test]
fn the_snapshot_unfolds_without_drift_into_the_effective_settings_with_the_pins_named() {
    let directory = TempDirectory::new("snapshot-effective");
    let store = store_with(
        &directory,
        LaunchPins {
            metering_period: Some(period(9)),
            ..LaunchPins::default()
        },
    );
    store.apply(SettingChange::MeteringPeriod(period(2)));

    let text = effective_settings_snapshot_text(&store).expect("снимок построился");
    let unfolded = unfold_settings_snapshot(&text).expect("снимок разворачивается");

    let effective = EffectiveSettings::of(&store.snapshot().settings, &store.launch_pins());
    assert_eq!(
        unfolded.origin,
        SnapshotOrigin::Envelope,
        "конверт приложения, а не копия файла"
    );
    assert!(unfolded.drift.is_empty(), "расхождений нет: {:?}", unfolded.drift);
    assert_eq!(unfolded.settings, effective.settings);
    assert_eq!(unfolded.settings.advanced.metering_period, period(9), "закреп применён");
    assert_eq!(unfolded.pinned, ["metering_period"]);
}

#[test]
fn the_source_builds_the_snapshot_at_the_moment_of_the_scene_not_at_assembly() {
    let directory = TempDirectory::new("snapshot-source");
    let store = store_with(&directory, LaunchPins::default());
    let source = settings_snapshot_source(store.clone());
    store.apply(SettingChange::MeteringPeriod(period(4)));

    let ConfigTextSource::Provider { part, build } = source else {
        panic!("источник — поставщик текста в момент снимка");
    };
    let text = build().expect("снимок построился");

    assert_eq!(part, ConfigPart::AppSettings);
    let unfolded = unfold_settings_snapshot(&text).expect("разворачивается");
    assert_eq!(
        unfolded.settings.advanced.metering_period,
        period(4),
        "изменение после сборки источника попало в снимок"
    );
}
