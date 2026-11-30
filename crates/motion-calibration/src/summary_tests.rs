use super::*;
use crate::axes_fit::{AxesFit, AxesNotFitted};

fn estimated(best_offset_ms: f64, at_range_edge: bool) -> ClockScanResult {
    ClockScanResult::Estimated {
        best_offset_ms,
        median_residual_at_best_px: 0.1,
        median_residual_at_zero_px: 0.5,
        pairs_used: 40,
        at_range_edge,
    }
}

fn fitted(focal_ratio: f64, verdict: AxesVerdict) -> AxesResult {
    AxesResult::Fitted(AxesFit {
        pairs_used: 40,
        measured: [[0.0; 3]; 2],
        expected: [[0.0; 3]; 2],
        effective_focal_px: 1000.0 * focal_ratio,
        focal_ratio,
        relative_misfit: 0.01,
        verdict,
    })
}

#[test]
fn a_clock_minimum_at_the_edge_of_the_scan_is_not_an_estimate_for_the_camera() {
    assert_eq!(clock_estimate_for_summary(&estimated(3.0, false)), Some(3.0));
    assert_eq!(clock_estimate_for_summary(&estimated(-20.0, true)), None);
    assert_eq!(
        clock_estimate_for_summary(&ClockScanResult::NotEstimated {
            reason: "мало движения".to_owned()
        }),
        None
    );
}

#[test]
fn the_focal_of_a_series_with_mismatched_axes_does_not_enter_the_camera_median() {
    assert_eq!(
        focal_ratio_for_summary(&fitted(0.98, AxesVerdict::Consistent)),
        Some(0.98)
    );
    assert_eq!(focal_ratio_for_summary(&fitted(1.2, AxesVerdict::FocalOff)), Some(1.2));
    assert_eq!(focal_ratio_for_summary(&fitted(0.3, AxesVerdict::AxesMismatch)), None);
    assert_eq!(
        focal_ratio_for_summary(&AxesResult::NotFitted(AxesNotFitted {
            reason: "мало пар".to_owned()
        })),
        None
    );
}
