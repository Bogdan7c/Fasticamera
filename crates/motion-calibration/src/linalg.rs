//! Подгонка осей по МНК. Систему нормальных уравнений решает общий решатель модуля движения
//! (`camera_motion::image_align::linear_solve`), своего решателя здесь нет — без дублирования.

use camera_motion::image_align::linear_solve::solve_normal_equations;

/// Подгонка по МНК `y ≈ coefficients · x` для `x` из трёх чисел.
///
/// К диагонали нормальной матрицы добавляется `ridge_fraction · след/3`: направление, по которому
/// движения не было (например, наклон кадра у ручной съёмки), получает коэффициент ≈ 0, а не
/// случайное число из шума. Нет точек — `None`.
pub fn fit_linear_3(points: &[([f64; 3], f64)], ridge_fraction: f64) -> Option<[f64; 3]> {
    if points.is_empty() {
        return None;
    }
    let mut normal = [[0.0; 3]; 3];
    let mut right_side = [0.0; 3];
    for (x, y) in points {
        for row in 0..3 {
            right_side[row] += x[row] * y;
            for column in 0..3 {
                normal[row][column] += x[row] * x[column];
            }
        }
    }
    let ridge = ridge_fraction * (normal[0][0] + normal[1][1] + normal[2][2]) / 3.0;
    for (index, row) in normal.iter_mut().enumerate() {
        row[index] += ridge;
    }
    solve_normal_equations(&normal, &right_side)
}

#[cfg(test)]
#[path = "linalg_tests.rs"]
mod linalg_tests;
