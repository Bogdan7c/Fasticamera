//! Тесты робастных оценок: выброс не раздувает дисперсию, но попадает в счётчик.

use super::*;

#[test]
fn median_handles_odd_even_and_empty() {
    assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
    assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), Some(2.5));
    assert_eq!(median(&[]), None);
}

#[test]
fn outliers_are_excluded_and_counted() {
    // Плотное ядро 0..9 и два горячих значения.
    let mut values: Vec<f64> = (0..100).map(|i| f64::from(i % 10)).collect();
    values.push(500.0);
    values.push(-400.0);
    let plain_mean = values.iter().sum::<f64>() / values.len() as f64;
    let plain_variance = values.iter().map(|v| (v - plain_mean).powi(2)).sum::<f64>() / (values.len() - 1) as f64;
    let trimmed = trimmed_variance(&values, 5.0);
    assert_eq!(trimmed.excluded, 2);
    assert_eq!(trimmed.kept, 100);
    // Дисперсия ядра 0..9 равномерная: 8,25·100/99 ≈ 8,33; обычная раздута выбросами на порядки.
    assert!((trimmed.variance - 8.333).abs() < 0.01, "{}", trimmed.variance);
    assert!(plain_variance > 1000.0);
}

#[test]
fn constant_values_have_zero_variance_and_no_exclusions() {
    let trimmed = trimmed_variance(&[5.0; 20], 5.0);
    assert_eq!(trimmed.variance, 0.0);
    assert_eq!(trimmed.excluded, 0);
}
