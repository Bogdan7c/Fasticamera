//! Тесты действующих настроек: закрепы запуска подменяют выбор человека, имена закрепов названы.

use app_config::LaunchPins;
use settings_contract::{AppSettings, MeteringPeriod, PausePreviewSwitch, RawSceneSwitch};

use super::effective_settings::{EffectiveSettings, pinned_names};

fn period(value: u8) -> MeteringPeriod {
    MeteringPeriod::try_from(value).expect("допустимая частота замера")
}

#[test]
fn without_pins_the_effective_settings_are_the_chosen_ones_and_nothing_is_pinned() {
    let chosen = AppSettings::default();

    let effective = EffectiveSettings::of(&chosen, &LaunchPins::default());

    assert_eq!(effective.settings, chosen);
    assert!(effective.pinned.is_empty());
}

#[test]
fn every_pin_replaces_the_chosen_value_and_is_named() {
    let mut chosen = AppSettings::default();
    chosen.advanced.metering_period = period(2);
    chosen.debug.raw_scene = RawSceneSwitch::Off;
    chosen.debug.pause_preview = PausePreviewSwitch::Off;
    let pins = LaunchPins {
        metering_period: Some(period(9)),
        raw_scene: Some(RawSceneSwitch::On),
        pause_preview: Some(PausePreviewSwitch::On),
    };

    let effective = EffectiveSettings::of(&chosen, &pins);

    assert_eq!(effective.settings.advanced.metering_period, period(9));
    assert_eq!(effective.settings.debug.raw_scene, RawSceneSwitch::On);
    assert_eq!(effective.settings.debug.pause_preview, PausePreviewSwitch::On);
    assert_eq!(effective.pinned, ["metering_period", "raw_scene", "pause_preview"]);
    assert_eq!(chosen.advanced.metering_period, period(2), "выбор человека не тронут");
}

#[test]
fn a_pin_set_to_off_is_still_a_pin() {
    let pins = LaunchPins {
        raw_scene: Some(RawSceneSwitch::Off),
        ..LaunchPins::default()
    };

    assert_eq!(pinned_names(&pins), ["raw_scene"]);
}
