use super::*;

#[test]
fn fit_recovers_coefficients_and_zeroes_an_unexcited_direction() {
    // y = 2·x0 − 3·x1, третья координата всегда 0: её коэффициент обязан остаться ≈ 0.
    let points: Vec<([f64; 3], f64)> = (0..40)
        .map(|i| {
            let (a, b) = ((i as f64 * 0.37).sin(), (i as f64 * 0.91).cos());
            ([a, b, 0.0], 2.0 * a - 3.0 * b)
        })
        .collect();
    let fitted = fit_linear_3(&points, 1e-9).unwrap();
    assert!(
        (fitted[0] - 2.0).abs() < 1e-6 && (fitted[1] + 3.0).abs() < 1e-6,
        "{fitted:?}"
    );
    assert!(fitted[2].abs() < 1e-9, "{fitted:?}");
    assert_eq!(fit_linear_3(&[], 1e-9), None);
}
