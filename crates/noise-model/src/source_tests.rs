use camera_contract::frame_passport::{NoiseModelCoefficients, NoiseProfile};

use super::{
    InvalidPlausibility, NoiseModelProvenance, NoiseModelResolution, ProfilePlausibility, RejectionReason,
    resolve_phone_profile,
};
use crate::units::{NoiseField, NormalizedSignal, QuadPosition};

fn pair(scale: f64, offset: f64) -> NoiseModelCoefficients {
    NoiseModelCoefficients { scale, offset }
}

/// Нормальный профиль с разными числами в каждом канале.
fn healthy_profile() -> NoiseProfile {
    NoiseProfile([
        pair(0.004, 0.000_02),
        pair(0.005, 0.000_03),
        pair(0.006, 0.000_04),
        pair(0.007, 0.000_05),
    ])
}

fn rejection_of(profile: &NoiseProfile) -> super::ProfileRejection {
    match resolve_phone_profile(Some(profile), &ProfilePlausibility::default()) {
        NoiseModelResolution::ProfileRejected(rejection) => rejection,
        other => panic!("ожидался отказ, получено {other:?}"),
    }
}

#[test]
fn absent_profile_is_reported_as_absent_not_rejected() {
    assert_eq!(
        resolve_phone_profile(None, &ProfilePlausibility::default()),
        NoiseModelResolution::ProfileAbsent
    );
}

#[test]
fn healthy_profile_becomes_a_model_equal_to_it_in_every_channel() {
    let profile = healthy_profile();
    let NoiseModelResolution::Ready { model, provenance } =
        resolve_phone_profile(Some(&profile), &ProfilePlausibility::default())
    else {
        panic!("нормальный профиль должен дать модель");
    };
    assert_eq!(provenance, NoiseModelProvenance::PhoneProfile);
    for (position, expected) in QuadPosition::all().into_iter().zip(profile.0) {
        let channel = model.channel(position);
        assert_eq!(
            (channel.shot, channel.read),
            (expected.scale, expected.offset),
            "{position:?}"
        );
    }
    // Дисперсия по координатам берёт именно свой канал: (1, 0) — второй в профиле.
    let variance = model
        .raw_variance(QuadPosition::of_sample(1, 0), NormalizedSignal::new(0.4).unwrap())
        .value();
    assert!((variance - (0.005 * 0.4 + 0.000_03)).abs() < 1e-15);
}

#[test]
fn negative_shot_noise_is_rejected_with_its_channel_and_field() {
    let mut profile = healthy_profile();
    profile.0[2].scale = -0.001;
    let rejection = rejection_of(&profile);
    assert_eq!(
        (rejection.position, rejection.field),
        (QuadPosition::of_sample(0, 1), NoiseField::Shot)
    );
    assert_eq!(rejection.reason, RejectionReason::Negative { value: -0.001 });
}

#[test]
fn negative_read_noise_is_rejected_with_its_channel_and_field() {
    let mut profile = healthy_profile();
    profile.0[3].offset = -1.0;
    let rejection = rejection_of(&profile);
    assert_eq!(
        (rejection.position, rejection.field),
        (QuadPosition::of_sample(1, 1), NoiseField::Read)
    );
    assert_eq!(rejection.reason, RejectionReason::Negative { value: -1.0 });
}

#[test]
fn nan_and_infinity_are_rejected_as_not_finite() {
    let mut profile = healthy_profile();
    profile.0[1].scale = f64::NAN;
    let rejection = rejection_of(&profile);
    assert_eq!(
        (rejection.position, rejection.field),
        (QuadPosition::of_sample(1, 0), NoiseField::Shot)
    );
    assert!(matches!(rejection.reason, RejectionReason::NotFinite { value } if value.is_nan()));

    let mut profile = healthy_profile();
    profile.0[0].offset = f64::INFINITY;
    let rejection = rejection_of(&profile);
    assert_eq!(
        (rejection.position, rejection.field),
        (QuadPosition::of_sample(0, 0), NoiseField::Read)
    );
    assert_eq!(rejection.reason, RejectionReason::NotFinite { value: f64::INFINITY });
}

#[test]
fn zero_shot_noise_is_rejected() {
    let mut profile = healthy_profile();
    profile.0[1].scale = 0.0;
    let rejection = rejection_of(&profile);
    assert_eq!(
        (rejection.position, rejection.field),
        (QuadPosition::of_sample(1, 0), NoiseField::Shot)
    );
    assert_eq!(rejection.reason, RejectionReason::ZeroShotNoise);
}

#[test]
fn implausibly_large_noise_is_rejected_by_the_configured_limit() {
    // σ при белом: sqrt(4) = 2 против порога 0,5 по умолчанию.
    let mut profile = healthy_profile();
    profile.0[0].scale = 4.0;
    let rejection = rejection_of(&profile);
    assert_eq!(
        (rejection.position, rejection.field),
        (QuadPosition::of_sample(0, 0), NoiseField::Shot)
    );
    assert_eq!(
        rejection.reason,
        RejectionReason::ImplausiblyLarge {
            sigma_at_white: 2.0,
            limit: 0.5
        }
    );

    // Шум чтения огромный сам по себе.
    let mut profile = healthy_profile();
    profile.0[3].offset = 1.0;
    let rejection = rejection_of(&profile);
    assert_eq!(
        (rejection.position, rejection.field),
        (QuadPosition::of_sample(1, 1), NoiseField::Read)
    );

    // Каждый член в пределах порога, а вместе — нет: 0,2 + 0,2 = 0,4 → σ ≈ 0,632 > 0,5.
    let mut profile = healthy_profile();
    profile.0[2] = pair(0.2, 0.2);
    let rejection = rejection_of(&profile);
    assert_eq!(
        (rejection.position, rejection.field),
        (QuadPosition::of_sample(0, 1), NoiseField::VarianceAtWhite)
    );
}

#[test]
fn the_plausibility_limit_is_a_setting_not_a_constant() {
    let mut profile = healthy_profile();
    profile.0[0].scale = 0.04; // σ при белом ≈ 0,2
    let strict = ProfilePlausibility::with_max_sigma_at_white(0.1).unwrap();
    assert!(matches!(
        resolve_phone_profile(Some(&profile), &strict),
        NoiseModelResolution::ProfileRejected(_)
    ));
    assert!(matches!(
        resolve_phone_profile(Some(&profile), &ProfilePlausibility::default()),
        NoiseModelResolution::Ready { .. }
    ));
    assert_eq!(
        ProfilePlausibility::with_max_sigma_at_white(0.0),
        Err(InvalidPlausibility { value: 0.0 })
    );
    assert!(ProfilePlausibility::with_max_sigma_at_white(f64::NAN).is_err());
}
