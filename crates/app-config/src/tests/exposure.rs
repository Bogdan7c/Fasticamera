//! Тесты настроек темноты в группе «Экспозиция»: применение, сохранение и миграция со старых файлов v1.

use serde_json::json;
use settings_contract::{LowLightIsoThreshold, LowLightMaxShutter, LowLightPrioritySetting, SettingChange};
use std::fs;

use super::{FILE_NAME, applied, open, read_json};
use crate::test_support::TempDir;
use crate::{ChangeOutcome, LoadOutcome};

#[test]
fn low_light_priority_and_iso_threshold_persist_and_repeat_is_unchanged() {
    let dir = TempDir::new("low-light-exposure");
    {
        let opened = open(dir.path());
        let initial = opened.store.snapshot().settings.exposure;
        assert_eq!(initial.low_light_priority, LowLightPrioritySetting::FrameRateFirst);
        assert_eq!(initial.low_light_iso_threshold, LowLightIsoThreshold::Iso800);
        assert_eq!(initial.low_light_max_shutter, LowLightMaxShutter::Fps20);

        let after_priority = applied(
            opened
                .store
                .apply(SettingChange::LowLightPriority(LowLightPrioritySetting::ShutterFirst)),
        );
        assert_eq!(
            after_priority.settings.exposure.low_light_priority,
            LowLightPrioritySetting::ShutterFirst
        );
        assert!(matches!(
            opened
                .store
                .apply(SettingChange::LowLightPriority(LowLightPrioritySetting::ShutterFirst)),
            ChangeOutcome::AlreadyInState
        ));

        let after_iso = applied(
            opened
                .store
                .apply(SettingChange::LowLightIsoThreshold(LowLightIsoThreshold::Iso400)),
        );
        assert_eq!(
            after_iso.settings.exposure.low_light_iso_threshold,
            LowLightIsoThreshold::Iso400
        );

        let after_shutter = applied(
            opened
                .store
                .apply(SettingChange::LowLightMaxShutter(LowLightMaxShutter::Fps5)),
        );
        assert_eq!(
            after_shutter.settings.exposure.low_light_max_shutter,
            LowLightMaxShutter::Fps5
        );
        assert!(matches!(
            opened
                .store
                .apply(SettingChange::LowLightMaxShutter(LowLightMaxShutter::Fps5)),
            ChangeOutcome::AlreadyInState
        ));
    }

    let raw = read_json(dir.path());
    assert_eq!(
        raw["settings"]["exposure"]["low_light_priority"],
        json!("shutter_first")
    );
    assert_eq!(raw["settings"]["exposure"]["low_light_iso_threshold"], json!("iso_400"));
    assert_eq!(raw["settings"]["exposure"]["low_light_max_shutter"], json!("fps_5"));

    let reopened = open(dir.path());
    assert_eq!(
        reopened.store.snapshot().settings.exposure.low_light_priority,
        LowLightPrioritySetting::ShutterFirst
    );
    assert_eq!(
        reopened.store.snapshot().settings.exposure.low_light_iso_threshold,
        LowLightIsoThreshold::Iso400
    );
    assert_eq!(
        reopened.store.snapshot().settings.exposure.low_light_max_shutter,
        LowLightMaxShutter::Fps5
    );
}

#[test]
fn v1_file_without_low_light_exposure_fields_reads_with_defaults() {
    let dir = TempDir::new("low-light-old-file");
    fs::write(
        dir.path().join(FILE_NAME),
        br#"{"schema_version":1,"settings":{"exposure":{"flicker":"mains_50_hz","ev_step":"half","ev_range":"two_stops"}},"imported":{"legacy_white":true}}"#,
    )
    .expect("запись");
    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: Some(1) });
    let exposure = opened.store.snapshot().settings.exposure;
    assert_eq!(exposure.low_light_priority, LowLightPrioritySetting::FrameRateFirst);
    assert_eq!(exposure.low_light_iso_threshold, LowLightIsoThreshold::Iso800);
    assert_eq!(exposure.low_light_max_shutter, LowLightMaxShutter::Fps20);
    assert_eq!(exposure.flicker, settings_contract::FlickerProtection::Mains50Hz);
    assert_eq!(exposure.ev_step, settings_contract::EvStep::Half);
}
