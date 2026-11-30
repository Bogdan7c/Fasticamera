//! Тесты подгонки: точная прямая восстанавливается, веса не дают выбросу увести подгонку.

use super::*;

fn exact_points(shot: f64, read: f64, signals: &[f64]) -> Vec<FitPoint> {
    signals
        .iter()
        .map(|&signal| FitPoint {
            signal,
            variance: shot * signal + read,
            degrees_of_freedom: 1000.0,
        })
        .collect()
}

#[test]
fn exact_line_is_recovered() {
    let points = exact_points(6.6e-5, 1.3e-7, &[0.0, 0.01, 0.05, 0.1, 0.3, 0.7]);
    match fit_noise_line(&points, 3) {
        FitOutcome::Fitted(fit) => {
            assert!((fit.shot - 6.6e-5).abs() < 1e-12, "S = {}", fit.shot);
            assert!((fit.read - 1.3e-7).abs() < 1e-13, "O = {}", fit.read);
            assert_eq!(fit.bins_used, 6);
        }
        other => panic!("ожидалась подгонка, получено {other:?}"),
    }
}

#[test]
fn low_weight_outlier_does_not_drag_the_fit() {
    // Точка с огромной дисперсией, но почти без степеней свободы, почти не влияет.
    let mut points = exact_points(1e-4, 1e-6, &[0.0, 0.02, 0.1, 0.4]);
    points.push(FitPoint {
        signal: 0.2,
        variance: 1e-3,
        degrees_of_freedom: 0.5,
    });
    match fit_noise_line(&points, 3) {
        FitOutcome::Fitted(fit) => {
            assert!((fit.shot / 1e-4 - 1.0).abs() < 0.05, "S = {}", fit.shot);
        }
        other => panic!("ожидалась подгонка, получено {other:?}"),
    }
}

#[test]
fn too_few_or_flat_data_gives_distinct_outcomes() {
    let few = exact_points(1e-4, 1e-6, &[0.1, 0.2]);
    assert_eq!(
        fit_noise_line(&few, 3),
        FitOutcome::NotEnoughBins {
            available: 2,
            required: 3
        }
    );
    let flat = exact_points(1e-4, 1e-6, &[0.2, 0.2, 0.2]);
    assert_eq!(fit_noise_line(&flat, 3), FitOutcome::SignalRangeTooNarrow);
}
