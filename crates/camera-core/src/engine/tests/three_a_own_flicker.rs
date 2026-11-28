//! Защита от мерцания на лету («Выкл / 50 Гц / 60 Гц»): команда меняет следующий запрос камеры.
//!
//! Наш AE: кратность выдержки в плане (10 мс при 50 Гц, 8,33 мс при 60 Гц, свободна при «Выкл»).
//! Вендорский AE: режим ANTIBANDING, который движок передаёт бэкенду перед запросом, и запрос обязан
//! уйти заново, даже когда изменилась только частота сети.

use std::time::Duration;

use camera_contract::auto_exposure::ProposalConvergence;
use camera_contract::three_a::{FlickerProtectionSetting, MainsFrequency};

use super::three_a_own::OwnRig;
use super::*;

const PROTECT_50: FlickerProtectionSetting = FlickerProtectionSetting::Protect(MainsFrequency::Hz50);
const PROTECT_60: FlickerProtectionSetting = FlickerProtectionSetting::Protect(MainsFrequency::Hz60);
/// Полупериод сети 60 Гц так, как его считает движок (целые наносекунды).
const HALF_PERIOD_60_NANOS: u128 = 8_333_333;

fn set(rig: &mut Rig, setting: FlickerProtectionSetting) -> CommandOutcome {
    rig.send(CameraCommand::SetFlickerProtection { setting })
}

/// Стенд с нашим AE, защита выключена (умолчание конфига), сцена 1,2 с·ISO принята.
fn own_rig_with_scene() -> OwnRig {
    let mut own = OwnRig::with_exposure_config(crate::three_a_own::OwnExposureConfig::default());
    let first = own.feed_repeating(None);
    own.propose(first, 1.2, ProposalConvergence::Settled);
    own
}

#[test]
fn own_exposure_follows_the_flicker_setting_off_to_50_to_60_and_back_without_reopening_the_camera() {
    let mut own = own_rig_with_scene();
    assert_eq!(
        own.sensor(),
        (Duration::from_millis(12), 100),
        "защита выключена: выдержка свободна"
    );
    own.rig.fake.take_calls();

    assert_eq!(set(&mut own.rig, PROTECT_50), CommandOutcome::Accepted);
    assert_eq!(own.sensor(), (Duration::from_millis(10), 120), "50 Гц: кратно 10 мс");
    assert_eq!(
        call_names(&own.rig.fake.take_calls()),
        ["set_repeating_request"],
        "перестроен только запрос: устройство и сессия те же"
    );

    assert_eq!(set(&mut own.rig, PROTECT_60), CommandOutcome::Accepted);
    let (exposure, _iso) = own.sensor();
    assert_ne!(exposure, Duration::from_millis(10), "кратность сменилась");
    assert_eq!(
        exposure.as_nanos() % HALF_PERIOD_60_NANOS,
        0,
        "60 Гц: кратно 8,33 мс, получили {exposure:?}"
    );
    own.rig.fake.take_calls();

    assert_eq!(
        set(&mut own.rig, FlickerProtectionSetting::Off),
        CommandOutcome::Accepted
    );
    assert_eq!(own.sensor(), (Duration::from_millis(12), 100), "снова свободна");
    assert_eq!(call_names(&own.rig.fake.take_calls()), ["set_repeating_request"]);
    assert_eq!(own.rig.state_name(), "streaming");
}

#[test]
fn repeating_the_same_flicker_setting_is_already_in_state_and_touches_nothing() {
    let mut own = own_rig_with_scene();
    assert_eq!(
        set(&mut own.rig, FlickerProtectionSetting::Off),
        CommandOutcome::AlreadyInState,
        "на старте защита выключена"
    );
    assert_eq!(set(&mut own.rig, PROTECT_50), CommandOutcome::Accepted);
    own.rig.fake.take_calls();
    assert_eq!(set(&mut own.rig, PROTECT_50), CommandOutcome::AlreadyInState);
    assert!(own.rig.fake.take_calls().is_empty(), "повтор запрос не перестраивает");
    assert_eq!(own.sensor(), (Duration::from_millis(10), 120));
}

#[test]
fn vendor_exposure_resends_the_request_when_only_the_mains_frequency_changed() {
    let mut rig = Rig::new();
    rig.start_streaming_on_wide();
    let before = rig.fake.repeating_request().expect("запрос идёт");

    assert_eq!(
        set(&mut rig, PROTECT_50),
        CommandOutcome::AlreadyInState,
        "умолчание конфига Android — 50 Гц"
    );
    assert!(rig.fake.take_calls().is_empty());

    assert_eq!(set(&mut rig, PROTECT_60), CommandOutcome::Accepted);
    assert_eq!(
        call_names(&rig.fake.take_calls()),
        ["set_repeating_request"],
        "запрос ушёл заново, хотя план управления тот же"
    );
    assert_eq!(rig.fake.repeating_request(), Some(before), "изменилась только защита");
    assert_eq!(
        rig.fake.flicker_protection(),
        Some(PROTECT_60),
        "бэкенд знает новую частоту"
    );

    assert_eq!(set(&mut rig, FlickerProtectionSetting::Off), CommandOutcome::Accepted);
    assert_eq!(rig.fake.flicker_protection(), Some(FlickerProtectionSetting::Off));
    assert_eq!(rig.state_name(), "streaming");
}

#[test]
fn a_flicker_choice_made_without_a_camera_is_remembered_and_reaches_the_first_request() {
    let mut rig = Rig::new();
    assert_eq!(set(&mut rig, PROTECT_60), CommandOutcome::Accepted);
    assert!(rig.fake.take_calls().is_empty(), "камеры нет — бэкенду нечего делать");
    assert_eq!(rig.fake.flicker_protection(), None);

    rig.start_streaming_on_wide();
    assert_eq!(
        rig.fake.flicker_protection(),
        Some(PROTECT_60),
        "первый же запрос построен по выбору человека"
    );
}
