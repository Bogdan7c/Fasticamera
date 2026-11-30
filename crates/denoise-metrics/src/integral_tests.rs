use super::*;

fn naive_box_mean(values: &[f32], width: usize, height: usize, radius: usize, x: usize, y: usize) -> f32 {
    let mut total = 0.0_f64;
    let mut count = 0.0_f64;
    for row in y.saturating_sub(radius)..(y + radius + 1).min(height) {
        for column in x.saturating_sub(radius)..(x + radius + 1).min(width) {
            total += f64::from(values[row * width + column]);
            count += 1.0;
        }
    }
    (total / count) as f32
}

#[test]
fn box_mean_equals_naive_window_average_including_borders() {
    let (width, height) = (13, 9);
    let values: Vec<f32> = (0..width * height)
        .map(|i| ((i * 37) % 11) as f32 * 0.1 - 0.3)
        .collect();
    for radius in [1, 2, 5] {
        let fast = box_mean(&values, width, height, radius);
        for y in 0..height {
            for x in 0..width {
                let expected = naive_box_mean(&values, width, height, radius, x, y);
                assert!((fast[y * width + x] - expected).abs() < 1e-5, "r={radius} ({x},{y})");
            }
        }
    }
}

#[test]
fn high_pass_removes_constant_and_keeps_checkerboard() {
    let constant = high_pass(&[0.4; 36], 6, 6, 1);
    assert!(constant.iter().all(|v| v.abs() < 1e-6));
    let checker: Vec<f32> = (0..36)
        .map(|i| if (i % 6 + i / 6) % 2 == 0 { 1.0 } else { -1.0 })
        .collect();
    let detail = high_pass(&checker, 6, 6, 1);
    // В глубине кадра шахматка почти полностью остаётся (окно 3×3 даёт среднее ±1/9).
    assert!(detail[2 * 6 + 2].abs() > 0.8);
}
