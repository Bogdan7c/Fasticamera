//! Команда `SetVideoMotionShutterCap` через движок: следующий запрос камеры несёт выдержку под потолком,
//! повтор значения — `AlreadyInState`, снятие потолка возвращает прежний запрос.

use std::time::Duration;

use camera_contract::auto_exposure::ProposalConvergence;
use camera_contract::three_a::{MotionShutterCap, ThreeAProfile};

use super::three_a_own::OwnRig;
use super::three_a_support::streaming_rig;
use super::*;

const CAP: Duration = Duration::from_nanos(8_333_333);

fn set_cap(rig: &mut Rig, cap: MotionShutterCap) -> CommandOutcome {
    rig.send(CameraCommand::SetVideoMotionShutterCap { cap })
}

/// Стенд с нашим AE в профиле «Видео» и принятой сценой 5 с·ISO (света хватает: ISO под порогом).
fn own_rig_in_video_with_scene() -> OwnRig {
    let mut own = OwnRig::with_exposure_config(crate::three_a_own::OwnExposureConfig::default());
    own.rig.send(CameraCommand::SetThreeAProfile {
        profile: ThreeAProfile::Video,
    });
    let first = own.feed_repeating(None);
    own.propose(first, 5.0, ProposalConvergence::Settled);
    own
}

#[test]
fn the_command_moves_the_next_repeating_request_under_the_cap_and_off_restores_it() {
    let mut own = own_rig_in_video_with_scene();
    let (free_shutter, free_iso) = own.sensor();
    assert!(
        free_shutter > CAP,
        "контроль: без потолка выдержка длиннее 1/120 с ({free_shutter:?})"
    );

    assert_eq!(
        set_cap(&mut own.rig, MotionShutterCap::ACTION_AND_HORIZON),
        CommandOutcome::Accepted
    );
    let (capped_shutter, capped_iso) = own.sensor();
    assert!(capped_shutter <= CAP, "{capped_shutter:?} длиннее 1/120 с");
    assert!(capped_iso > free_iso, "ISO доплачивает: {capped_iso} против {free_iso}");
    let free_product = free_shutter.as_secs_f64() * f64::from(free_iso);
    let capped_product = capped_shutter.as_secs_f64() * f64::from(capped_iso);
    assert!((capped_product / free_product - 1.0).abs() < 0.02, "яркость сохранена");

    assert_eq!(
        set_cap(&mut own.rig, MotionShutterCap::ACTION_AND_HORIZON),
        CommandOutcome::AlreadyInState
    );
    assert_eq!(set_cap(&mut own.rig, MotionShutterCap::Off), CommandOutcome::Accepted);
    assert_eq!(own.sensor(), (free_shutter, free_iso), "потолок снят: запрос прежний");
}

#[test]
fn the_cap_does_not_touch_the_photo_profile_request() {
    let mut own = OwnRig::with_exposure_config(crate::three_a_own::OwnExposureConfig::default());
    let first = own.feed_repeating(None);
    own.propose(first, 5.0, ProposalConvergence::Settled);
    let before = own.sensor();
    assert_eq!(
        set_cap(&mut own.rig, MotionShutterCap::ACTION_AND_HORIZON),
        CommandOutcome::Accepted
    );
    assert_eq!(own.sensor(), before, "в фото потолок не действует");
}

#[test]
fn vendor_exposure_accepts_the_command_and_keeps_its_request() {
    let mut rig = streaming_rig();
    rig.send(CameraCommand::SetThreeAProfile {
        profile: ThreeAProfile::Video,
    });
    let before = rig.fake.repeating_request().expect("запрос идёт").1.exposure;
    assert_eq!(
        set_cap(&mut rig, MotionShutterCap::ACTION_AND_HORIZON),
        CommandOutcome::Accepted
    );
    assert_eq!(
        rig.fake.repeating_request().expect("запрос идёт").1.exposure,
        before,
        "вендорский AE потолок не поддерживает: запрос не меняется (известное ограничение)"
    );
}
