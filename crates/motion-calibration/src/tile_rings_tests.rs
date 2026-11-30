use super::*;

fn sample(radius: f64, gyro: f64, ratio: f64) -> TileSample {
    TileSample {
        radius_fraction: radius,
        gyro: Shift { x: gyro, y: 0.0 },
        image: Shift {
            x: gyro * ratio,
            y: 0.0,
        },
    }
}

const BOUNDS: RingBounds = RingBounds {
    inner: 0.35,
    outer: 0.65,
};

#[test]
fn each_tile_lands_in_its_ring_and_the_ratio_is_the_slope_through_zero() {
    let samples = vec![
        sample(0.2, 4.0, 1.0),
        sample(0.2, -8.0, 1.0),
        sample(0.5, 5.0, 0.95),
        sample(0.5, -3.0, 0.95),
        sample(0.8, 6.0, 0.85),
        sample(0.65, -2.0, 0.85),
    ];
    let rings = ring_ratios(&samples, &BOUNDS, 1e-9);
    let tiles: Vec<usize> = rings.iter().map(|ring| ring.tiles).collect();
    assert_eq!(tiles, vec![2, 2, 2], "граница 0,65 относится к краю");
    let ratios: Vec<f64> = rings.iter().map(|ring| ring.image_over_gyro.unwrap()).collect();
    for (found, expected) in ratios.iter().zip([1.0, 0.95, 0.85]) {
        assert!((found - expected).abs() < 1e-12, "{ratios:?}");
    }
}

#[test]
fn a_ring_without_gyro_motion_has_no_ratio_instead_of_a_wild_one() {
    let samples = vec![sample(0.1, 0.0, 1.0), sample(0.9, 3.0, 1.0)];
    let rings = ring_ratios(&samples, &BOUNDS, 1e-9);
    assert_eq!(rings[0].image_over_gyro, None);
    assert_eq!(rings[1].tiles, 0);
    assert_eq!(rings[1].image_over_gyro, None);
    assert_eq!(rings[2].image_over_gyro, Some(1.0));
}
