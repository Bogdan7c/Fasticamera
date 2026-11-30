use super::*;

#[test]
fn samples_land_in_the_right_zones_with_boundary_going_up() {
    let thresholds = ZoneThresholds::default();
    let luma = [-0.01, 0.0, 0.004, 0.005, 0.02, 0.03, 0.2, 0.25, 0.9];
    let map = ZoneMap::from_reference_luma(&luma, &thresholds).unwrap();
    let zones: Vec<Zone> = (0..luma.len()).map(|i| map.zone_of(i)).collect();
    assert_eq!(
        zones,
        [
            Zone::DeepShadows,
            Zone::DeepShadows,
            Zone::DeepShadows,
            Zone::Shadows,
            Zone::Shadows,
            Zone::Midtones,
            Zone::Midtones,
            Zone::Highlights,
            Zone::Highlights
        ]
    );
    assert_eq!(Zone::ALL.map(|zone| map.quad_count(zone)), [3, 2, 2, 2]);
}

#[test]
fn zone_without_samples_has_zero_count() {
    let map = ZoneMap::from_reference_luma(&[0.5, 0.6], &ZoneThresholds::default()).unwrap();
    assert_eq!(map.quad_count(Zone::DeepShadows), 0);
    assert_eq!(map.quad_count(Zone::Highlights), 2);
}

#[test]
fn non_increasing_thresholds_are_rejected() {
    let bad = ZoneThresholds {
        deep_shadows_upper: 0.03,
        shadows_upper: 0.03,
        midtones_upper: 0.25,
    };
    assert!(matches!(
        bad.validate(),
        Err(MetricsError::InvalidZoneThresholds { .. })
    ));
    assert!(ZoneMap::from_reference_luma(&[0.1], &bad).is_err());
    let not_finite = ZoneThresholds {
        midtones_upper: f32::NAN,
        ..ZoneThresholds::default()
    };
    assert!(not_finite.validate().is_err());
}
