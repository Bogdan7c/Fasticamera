use super::*;

/// Квадрат с известными значениями: R=1, G1=2, G2=4, B=8 → G=3, яркость=(1+6+8)/4=3,75,
/// R−G=−2, B−G=5. Для каждой раскладки значения расставляются по её схеме.
fn plane_with_known_quad(layout: CfaLayout) -> MosaicPlane {
    let mut samples = vec![0.0; 4];
    let mut green_seen = 0;
    for (slot, sample) in samples.iter_mut().enumerate() {
        *sample = match layout.channel_at(slot % 2, slot / 2) {
            CfaChannel::Red => 1.0,
            CfaChannel::Blue => 8.0,
            CfaChannel::Green => {
                green_seen += 1;
                if green_seen == 1 { 2.0 } else { 4.0 }
            }
        };
    }
    MosaicPlane::new(2, 2, layout, samples).unwrap()
}

#[test]
fn quad_decomposition_is_correct_for_every_layout() {
    for layout in [CfaLayout::Rggb, CfaLayout::Bggr, CfaLayout::Grbg, CfaLayout::Gbrg] {
        let quads = plane_with_known_quad(layout).to_quads();
        assert_eq!(quads.luma(), &[3.75], "{layout:?}");
        assert_eq!(quads.red_minus_green(), &[-2.0], "{layout:?}");
        assert_eq!(quads.blue_minus_green(), &[5.0], "{layout:?}");
    }
}

#[test]
fn quads_are_read_from_the_right_place_in_a_larger_plane() {
    // 4×2: левый квадрат (R=1,G=1,B=1) и правый (R=3,G=1,B=5) в раскладке RGGB.
    let samples = vec![1.0, 1.0, 3.0, 1.0, 1.0, 1.0, 1.0, 5.0];
    let quads = MosaicPlane::new(4, 2, CfaLayout::Rggb, samples).unwrap().to_quads();
    assert_eq!(quads.luma(), &[1.0, (3.0 + 2.0 + 5.0) / 4.0]);
    assert_eq!(quads.red_minus_green(), &[0.0, 2.0]);
    assert_eq!(quads.blue_minus_green(), &[0.0, 4.0]);
    assert_eq!((quads.width(), quads.height()), (2, 1));
}

#[test]
fn constructor_rejects_bad_input_with_distinct_errors() {
    assert_eq!(
        MosaicPlane::new(3, 2, CfaLayout::Rggb, vec![0.0; 6]).unwrap_err(),
        MetricsError::InvalidDimensions { width: 3, height: 2 }
    );
    assert!(matches!(
        MosaicPlane::new(2, 2, CfaLayout::Rggb, vec![0.0; 3]).unwrap_err(),
        MetricsError::SampleCountMismatch {
            expected: 4,
            actual: 3,
            ..
        }
    ));
    assert_eq!(
        MosaicPlane::new(2, 2, CfaLayout::Rggb, vec![0.0, f32::NAN, 0.0, 0.0]).unwrap_err(),
        MetricsError::NonFiniteSample { index: 1 }
    );
}

#[test]
fn shape_mismatch_distinguishes_size_from_layout() {
    let shape = MosaicPlane::new(2, 2, CfaLayout::Rggb, vec![0.0; 4]).unwrap().shape();
    let other_size = MosaicPlane::new(4, 2, CfaLayout::Rggb, vec![0.0; 8]).unwrap().shape();
    let other_layout = MosaicPlane::new(2, 2, CfaLayout::Bggr, vec![0.0; 4]).unwrap().shape();
    assert!(matches!(
        shape.ensure_matches(other_size),
        Err(MetricsError::DimensionsMismatch { actual_width: 4, .. })
    ));
    assert_eq!(
        shape.ensure_matches(other_layout),
        Err(MetricsError::LayoutMismatch {
            expected: CfaLayout::Rggb,
            actual: CfaLayout::Bggr
        })
    );
    assert_eq!(shape.ensure_matches(shape), Ok(()));
}
