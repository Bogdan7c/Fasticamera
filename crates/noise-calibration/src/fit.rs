//! Взвешенная подгонка `дисперсия = S·x + O` по корзинам одной камеры/ISO/позиции.
//!
//! Вес корзины — обратная дисперсия её оценки: средняя дисперсия по `ν` степеням свободы имеет
//! относительную погрешность `sqrt(2/ν)`, поэтому `вес = ν / (2·v²)`, где `v` — дисперсия по модели.
//! Модель неизвестна заранее, поэтому веса пересчитываются от подгонки (несколько итераций).

use serde::Serialize;

/// Точка подгонки: сигнал, измеренная дисперсия и степени свободы корзины.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitPoint {
    /// Средний нормированный сигнал корзины.
    pub signal: f64,
    /// Средняя измеренная дисперсия (нормированные единицы).
    pub variance: f64,
    /// Суммарные степени свободы оценки.
    pub degrees_of_freedom: f64,
}

/// Результат подгонки.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct LinearNoiseFit {
    /// Дробовой коэффициент `S`.
    pub shot: f64,
    /// Шум чтения `O`.
    pub read: f64,
    /// Стандартная ошибка `S` по весам.
    pub shot_standard_error: f64,
    /// Стандартная ошибка `O` по весам.
    pub read_standard_error: f64,
    /// Сколько корзин вошло.
    pub bins_used: usize,
}

/// Исход подгонки: данных может не хватать — это не ошибка и не ноль.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FitOutcome {
    /// Подгонка выполнена.
    Fitted(LinearNoiseFit),
    /// Корзин меньше минимума.
    NotEnoughBins {
        /// Сколько корзин есть.
        available: usize,
        /// Сколько нужно.
        required: usize,
    },
    /// Все корзины на одном уровне сигнала: наклон не определён.
    SignalRangeTooNarrow,
}

/// Число итераций пересчёта весов от модели.
const REWEIGHT_ITERATIONS: usize = 4;
/// Нижняя граница дисперсии модели в весе (защита от деления на ноль при отрицательной подгонке).
const MIN_MODEL_VARIANCE: f64 = 1e-12;

/// Подгоняет `S·x + O` по точкам.
pub fn fit_noise_line(points: &[FitPoint], min_bins: usize) -> FitOutcome {
    if points.len() < min_bins.max(2) {
        return FitOutcome::NotEnoughBins {
            available: points.len(),
            required: min_bins.max(2),
        };
    }
    // Сигнал не ниже нуля: дробовой шум под чёрным не растёт (как в `noise-model`).
    let signals: Vec<f64> = points.iter().map(|p| p.signal.max(0.0)).collect();
    let widest = signals.iter().cloned().fold(f64::MIN, f64::max) - signals.iter().cloned().fold(f64::MAX, f64::min);
    if widest <= 0.0 {
        return FitOutcome::SignalRangeTooNarrow;
    }
    // Первые веса — от измеренной дисперсии.
    let mut weights: Vec<f64> = points.iter().map(|p| weight(p, p.variance)).collect();
    let mut solution = None;
    for _ in 0..REWEIGHT_ITERATIONS {
        let Some(current) = solve_weighted(&signals, points, &weights) else {
            return FitOutcome::SignalRangeTooNarrow;
        };
        weights = signals
            .iter()
            .zip(points)
            .map(|(&signal, point)| weight(point, current.0 * signal + current.1))
            .collect();
        solution = Some(current);
    }
    let Some((shot, read)) = solution else {
        return FitOutcome::SignalRangeTooNarrow;
    };
    let Some(errors) = standard_errors(&signals, &weights) else {
        return FitOutcome::SignalRangeTooNarrow;
    };
    FitOutcome::Fitted(LinearNoiseFit {
        shot,
        read,
        shot_standard_error: errors.0,
        read_standard_error: errors.1,
        bins_used: points.len(),
    })
}

fn weight(point: &FitPoint, model_variance: f64) -> f64 {
    let variance = model_variance.max(MIN_MODEL_VARIANCE);
    point.degrees_of_freedom / (2.0 * variance * variance)
}

/// Решение 2×2 нормальных уравнений: `(S, O)`.
fn solve_weighted(signals: &[f64], points: &[FitPoint], weights: &[f64]) -> Option<(f64, f64)> {
    let (mut sw, mut sx, mut sxx, mut sy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for ((&x, point), &w) in signals.iter().zip(points).zip(weights) {
        sw += w;
        sx += w * x;
        sxx += w * x * x;
        sy += w * point.variance;
        sxy += w * x * point.variance;
    }
    let determinant = sw * sxx - sx * sx;
    // Относительная малость определителя: все x практически одинаковы.
    if determinant.abs() <= 1e-12 * (sw * sxx).abs() {
        return None;
    }
    Some(((sw * sxy - sx * sy) / determinant, (sxx * sy - sx * sxy) / determinant))
}

/// Стандартные ошибки `(S, O)` из ковариации `(XᵀWX)⁻¹`.
fn standard_errors(signals: &[f64], weights: &[f64]) -> Option<(f64, f64)> {
    let (mut sw, mut sx, mut sxx) = (0.0, 0.0, 0.0);
    for (&x, &w) in signals.iter().zip(weights) {
        sw += w;
        sx += w * x;
        sxx += w * x * x;
    }
    let determinant = sw * sxx - sx * sx;
    if determinant <= 0.0 {
        return None;
    }
    Some(((sw / determinant).sqrt(), (sxx / determinant).sqrt()))
}

#[cfg(test)]
#[path = "fit_tests.rs"]
mod tests;
