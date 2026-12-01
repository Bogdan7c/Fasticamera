use super::*;

fn geometry(width: u32, height: u32, left: u32, top: u32, layout: BayerLayout) -> PlaneGeometry {
    PlaneGeometry::new(PixelSize::new(width, height), PlaneOrigin { left, top }, layout).unwrap()
}

#[test]
fn colour_follows_buffer_parity_when_the_origin_is_odd() {
    // Буфер RGGB, угол действительной области в (1, 1): плоскость (0, 0) — буфер (1, 1) = синий.
    let odd = geometry(4, 4, 1, 1, BayerLayout::Rggb);
    assert_eq!(odd.colour_at(0, 0), MosaicColour::Blue);
    assert_eq!(odd.colour_at(1, 0), MosaicColour::GreenOnBlueRow);
    assert_eq!(odd.colour_at(0, 1), MosaicColour::GreenOnRedRow);
    assert_eq!(odd.colour_at(1, 1), MosaicColour::Red);
    assert_eq!(odd.quad_position(0, 0), QuadPosition::of_sample(1, 1));
    // Тот же буфер с чётным углом: (0, 0) — красный.
    assert_eq!(
        geometry(4, 4, 2, 0, BayerLayout::Rggb).colour_at(0, 0),
        MosaicColour::Red
    );
}

#[test]
fn every_layout_has_each_colour_exactly_once_per_quad() {
    for layout in [
        BayerLayout::Rggb,
        BayerLayout::Grbg,
        BayerLayout::Gbrg,
        BayerLayout::Bggr,
    ] {
        let mut colours: Vec<_> = QuadPosition::all().into_iter().map(|p| layout.colour_of(p)).collect();
        colours.sort_by_key(|colour| *colour as u8);
        colours.dedup();
        assert_eq!(colours.len(), 4, "{layout:?}");
    }
    assert_eq!(
        BayerLayout::Gbrg.colour_of(QuadPosition::of_sample(0, 1)),
        MosaicColour::Red
    );
}

#[test]
fn non_bayer_layouts_are_refused_with_the_layout() {
    assert_eq!(
        BayerLayout::try_from(CfaLayout::Mono),
        Err(UnsupportedLayout {
            layout: CfaLayout::Mono
        })
    );
    assert_eq!(BayerLayout::try_from(CfaLayout::Bggr), Ok(BayerLayout::Bggr));
}

#[test]
fn geometry_refuses_planes_without_a_full_quad_and_overflowing_origins() {
    let refused = PlaneGeometry::new(PixelSize::new(1, 8), PlaneOrigin { left: 0, top: 0 }, BayerLayout::Rggb);
    assert_eq!(
        refused,
        Err(PlaneGeometryError::SmallerThanQuad { width: 1, height: 8 })
    );
    let overflow = PlaneGeometry::new(
        PixelSize::new(4, 4),
        PlaneOrigin {
            left: u32::MAX - 1,
            top: 0,
        },
        BayerLayout::Rggb,
    );
    assert_eq!(overflow, Err(PlaneGeometryError::OutsideBufferCoordinates));
}

#[test]
fn mosaic_keeps_negative_values_and_refuses_non_finite_with_coordinates() {
    let plane_geometry = geometry(2, 2, 0, 0, BayerLayout::Rggb);
    let plane = MosaicPlane::new(plane_geometry, vec![-0.01, 0.0, -0.0, 0.5]).unwrap();
    assert_eq!(plane.value(0, 0), -0.01);
    assert_eq!(plane.value(0, 1).to_bits(), (-0.0f32).to_bits());
    let refused = MosaicPlane::new(plane_geometry, vec![0.0, 0.0, f32::NAN, 0.0]);
    assert!(matches!(
        refused,
        Err(PlaneError::InvalidValue {
            x: 0,
            y: 1,
            rule: PlaneValueRule::FiniteSignal,
            ..
        })
    ));
    assert_eq!(
        MosaicPlane::new(plane_geometry, vec![0.0; 3]),
        Err(PlaneError::LengthMismatch { expected: 4, actual: 3 })
    );
}

#[test]
fn gains_must_be_positive_and_counts_zero_or_at_least_one() {
    let plane_geometry = geometry(2, 2, 0, 0, BayerLayout::Rggb);
    let gains = GainPlane::new(plane_geometry, &[1.0, 2.0, 1.5, 3.0]).unwrap();
    assert_eq!(gains.gain(1, 1).value(), 3.0);
    assert!(matches!(
        GainPlane::new(plane_geometry, &[1.0, 0.0, 1.0, 1.0]),
        Err(PlaneError::InvalidValue {
            x: 1,
            y: 0,
            rule: PlaneValueRule::PositiveGain,
            ..
        })
    ));
    assert!(CountPlane::new(plane_geometry, vec![0.0, 1.0, 2.5, 8.0]).is_ok());
    assert!(matches!(
        CountPlane::new(plane_geometry, vec![0.0, 0.5, 1.0, 1.0]),
        Err(PlaneError::InvalidValue {
            x: 1,
            y: 0,
            rule: PlaneValueRule::ZeroOrAtLeastOneFrame,
            ..
        })
    ));
}
