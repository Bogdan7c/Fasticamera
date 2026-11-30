use super::*;

#[test]
fn quantiles_interpolate_and_ignore_non_finite_values() {
    let values = [4.0, f64::NAN, 1.0, 3.0, f64::INFINITY, 2.0, 5.0];
    let quantiles = Quantiles::of(&values);
    assert_eq!(quantiles.count, 5, "нечисла не считаются");
    assert_eq!(quantiles.p50, Some(3.0));
    assert!((quantiles.p90.unwrap() - 4.6).abs() < 1e-12, "{quantiles:?}");
    assert_eq!(quantiles.max, Some(5.0));
}

#[test]
fn empty_input_means_no_data_not_zero() {
    let quantiles = Quantiles::of(&[f64::NAN]);
    assert_eq!(quantiles.count, 0);
    assert_eq!((quantiles.p50, quantiles.p90, quantiles.max), (None, None, None));
    assert_eq!(median(&[]), None);
    assert_eq!(mean(&[]), None);
    assert_eq!(finite(f64::NAN), None);
    assert_eq!(finite(1.5), Some(1.5));
}

#[test]
fn median_of_even_count_is_the_midpoint() {
    assert_eq!(median(&[1.0, 2.0, 10.0, 20.0]), Some(6.0));
    assert_eq!(mean(&[1.0, 2.0, 3.0]), Some(2.0));
}

#[test]
fn a_single_quantile_matches_the_summary_and_skips_non_finite_values() {
    let values = [4.0, f64::NAN, 1.0, 3.0, 2.0, 5.0];
    assert_eq!(quantile(&values, 0.9), Quantiles::of(&values).p90);
    // 2 % от пяти значений: между первым и вторым (1 + 0,08).
    assert!((quantile(&values, 0.02).unwrap() - 1.08).abs() < 1e-12);
    assert_eq!(quantile(&[f64::NAN], 0.5), None);
}
