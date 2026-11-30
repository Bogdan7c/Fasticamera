//! Устойчивые сводки по спискам чисел: квантили и медиана. Нечисла (NaN, ±inf) в сводку не идут —
//! в отчёт они не попадают ни в каком виде, «нет данных» выражается пустым значением.

use serde::Serialize;

/// Число для отчёта: нечисло превращается в «нет данных».
pub fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

/// Конечные значения, отсортированные по возрастанию.
fn sorted_finite(values: &[f64]) -> Vec<f64> {
    let mut finite_values: Vec<f64> = values.iter().copied().filter(|value| value.is_finite()).collect();
    finite_values.sort_by(f64::total_cmp);
    finite_values
}

/// Квантиль `fraction` (0…1) отсортированного непустого списка с линейной интерполяцией.
fn quantile_of_sorted(sorted: &[f64], fraction: f64) -> f64 {
    let position = fraction.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    sorted[lower] + (sorted[upper] - sorted[lower]) * (position - lower as f64)
}

/// Квантиль `fraction` (0…1) конечных значений с линейной интерполяцией (как у [`Quantiles`]); пусто — `None`.
pub fn quantile(values: &[f64], fraction: f64) -> Option<f64> {
    let sorted = sorted_finite(values);
    (!sorted.is_empty()).then(|| quantile_of_sorted(&sorted, fraction))
}

/// Медиана конечных значений; пусто — `None`.
pub fn median(values: &[f64]) -> Option<f64> {
    let sorted = sorted_finite(values);
    (!sorted.is_empty()).then(|| quantile_of_sorted(&sorted, 0.5))
}

/// Среднее конечных значений; пусто — `None`.
pub fn mean(values: &[f64]) -> Option<f64> {
    let finite_values = sorted_finite(values);
    (!finite_values.is_empty()).then(|| finite_values.iter().sum::<f64>() / finite_values.len() as f64)
}

/// Медиана и 90-й процентиль и наибольшее значение набора.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Quantiles {
    /// Сколько конечных значений вошло.
    pub count: usize,
    pub p50: Option<f64>,
    pub p90: Option<f64>,
    pub max: Option<f64>,
}

impl Quantiles {
    /// Сводка набора; без конечных значений все поля пусты.
    pub fn of(values: &[f64]) -> Self {
        let sorted = sorted_finite(values);
        if sorted.is_empty() {
            return Self {
                count: 0,
                p50: None,
                p90: None,
                max: None,
            };
        }
        Self {
            count: sorted.len(),
            p50: Some(quantile_of_sorted(&sorted, 0.5)),
            p90: Some(quantile_of_sorted(&sorted, 0.9)),
            max: sorted.last().copied(),
        }
    }
}

#[cfg(test)]
#[path = "stats_tests.rs"]
mod stats_tests;
