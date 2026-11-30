//! Тесты временной статистики: сверка с прямой формулой и с разбиением на половины.

use super::*;

fn geometry() -> PlaneGeometry {
    PlaneGeometry {
        left: 0,
        top: 0,
        width: 2,
        height: 2,
    }
}

/// Кадры, в которых пиксель `i` принимает известные значения (прямая формула считается независимо).
fn frames() -> Vec<Vec<u16>> {
    vec![
        vec![100, 200, 300, 1023],
        vec![102, 200, 296, 1023],
        vec![98, 200, 304, 1000],
        vec![104, 200, 300, 1023],
        vec![96, 200, 300, 1023],
        vec![100, 200, 300, 1023],
    ]
}

fn direct_mean_and_variance(values: &[f64]) -> (f64, f64) {
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let variance = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (values.len() - 1) as f64;
    (mean, variance)
}

#[test]
fn welford_matches_direct_formula_and_counts_saturation() {
    let frames = frames();
    let split = SplitAccumulators::accumulate(geometry(), &frames, 1023, |_| None);
    let stats = split.all().finish();
    assert_eq!(stats.frame_count, 6);
    for pixel in 0..4 {
        let values: Vec<f64> = frames.iter().map(|frame| f64::from(frame[pixel])).collect();
        let (mean, variance) = direct_mean_and_variance(&values);
        assert!((stats.mean[pixel] - mean).abs() < 1e-9, "среднее пикселя {pixel}");
        assert!(
            (stats.variance[pixel] - variance).abs() < 1e-9,
            "дисперсия пикселя {pixel}"
        );
    }
    // Пиксель 3: пять отсчётов упёрлись в 1023, один (1000) — нет.
    assert_eq!(stats.saturated_samples, vec![0, 0, 0, 5]);
    // Постоянный пиксель имеет нулевую дисперсию.
    assert_eq!(stats.variance[1], 0.0);
}

#[test]
fn halves_are_independent_estimates_and_merge_back_to_the_whole() {
    let frames = frames();
    let split = SplitAccumulators::accumulate(geometry(), &frames, 1023, |_| None);
    assert_eq!(split.first_half.frame_count(), 3);
    assert_eq!(split.second_half.frame_count(), 3);
    let first = split.first_half.finish();
    // Первая половина — кадры 0..3: значения пикселя 0 равны 100, 102, 98.
    let (mean, variance) = direct_mean_and_variance(&[100.0, 102.0, 98.0]);
    assert!((first.mean[0] - mean).abs() < 1e-9);
    assert!((first.variance[0] - variance).abs() < 1e-9);
    // Склейка половин совпадает с накоплением всех кадров подряд.
    let mut straight = PixelAccumulator::new(geometry());
    for frame in &frames {
        straight.push_frame(frame, 1023, None);
    }
    let (merged, direct) = (split.all().finish(), straight.finish());
    for pixel in 0..4 {
        assert!((merged.mean[pixel] - direct.mean[pixel]).abs() < 1e-9);
        assert!((merged.variance[pixel] - direct.variance[pixel]).abs() < 1e-9);
    }
}

#[test]
fn correction_scales_only_the_signal_above_black() {
    // Один кадр без поправки и один с делением сигнала строки 0 на 2: чёрный 64 остаётся на месте.
    let scales = [0.5, 1.0];
    let black = [64.0; 4];
    let mut accumulator = PixelAccumulator::new(geometry());
    accumulator.push_frame(
        &[264, 264, 264, 264],
        1023,
        Some(FrameCorrection {
            black,
            row_scale: &scales,
        }),
    );
    let stats = accumulator.finish();
    // Строка 0: 64 + (264 − 64)·0,5 = 164; строка 1 без изменений.
    assert_eq!(stats.mean, vec![164.0, 164.0, 264.0, 264.0]);
}
