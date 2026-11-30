//! Тесты сборки отчёта: пропуски угла не теряются, отношения с нулевым знаменателем не дают inf/NaN.

use super::*;
use crate::binning::{BinKey, BinLevel};

#[test]
fn zero_or_non_finite_denominators_give_no_ratio() {
    assert_eq!(finite_ratio(2.0, 4.0), Some(0.5));
    assert_eq!(finite_ratio(2.0, 0.0), None);
    assert_eq!(finite_ratio(2.0, f64::NAN), None);
    assert_eq!(finite_ratio(f64::INFINITY, 1.0), None);
}

#[test]
fn corner_skip_reasons_survive_when_other_series_were_computed() {
    let mut computed = BinSet::default();
    computed.absorb_single_for_test(
        BinKey {
            position: 0,
            level: BinLevel::Step(3),
        },
        BinSums {
            pixels: 2000,
            degrees_of_freedom: 1.0,
            sum_signal: 100.0,
            sum_variance: 1.0,
            profile_pixels: 2000,
            profile_measured_sum: 1.0,
            profile_predicted_sum: 1.0,
        },
    );
    let ok = CornerCorrectedBins::Computed(computed, crate::corner::DroppedCornerPixels::default());
    let skipped = CornerCorrectedBins::Skipped(CornerSkipReason::NotCalibrated);
    let report = corrected_corner(&[&ok, &skipped], &AnalysisSettings::default());
    match report {
        CornerCorrectedReport::Computed {
            bins, skipped_reasons, ..
        } => {
            assert_eq!(bins.len(), 1);
            assert_eq!(skipped_reasons, vec![CornerSkipReason::NotCalibrated]);
        }
        other => panic!("ожидался Computed с пропусками, получено {other:?}"),
    }
    // Если посчитано всё, пропусков нет.
    let all_ok = corrected_corner(&[&ok], &AnalysisSettings::default());
    assert!(matches!(all_ok, CornerCorrectedReport::Computed { skipped_reasons, .. } if skipped_reasons.is_empty()));
}
