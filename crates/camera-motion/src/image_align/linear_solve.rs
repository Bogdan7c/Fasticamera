//! Маленькие системы нормальных уравнений `N·x = b` (3×3 для аффинной подгонки, 4×4 для плитки).
//!
//! Своя реализация (внешних линейных библиотек проект не берёт): масштабирование по диагонали и
//! исключение Гаусса с выбором главного элемента. Масштабирование нужно потому, что в одной системе
//! соседствуют величины разного порядка (яркость в тысячах, градиент в единицах, смещение в долях).

/// Главный элемент после масштабирования меньше этого — система вырождена (нет информации
/// по какому-то направлению), решения нет. После масштабирования диагональ равна 1, так что порог
/// безразмерный: он отсекает почти-коллинеарные столбцы, а не «маленькие» единицы измерения.
const SINGULAR_PIVOT: f64 = 1e-9;

/// Решает `matrix · x = rhs` для симметричной положительно полуопределённой `matrix`.
/// `None` — система вырождена или содержит нечисловые значения.
pub fn solve_normal_equations<const SIZE: usize>(
    matrix: &[[f64; SIZE]; SIZE],
    rhs: &[f64; SIZE],
) -> Option<[f64; SIZE]> {
    let scale = diagonal_scale(matrix)?;
    let mut augmented = scaled_augmented(matrix, rhs, &scale);

    for column in 0..SIZE {
        let pivot_row = best_pivot_row(&augmented, column);
        // NaN тоже попадает сюда: сравнение с ним ложно.
        if augmented[pivot_row][column].abs().partial_cmp(&SINGULAR_PIVOT) != Some(std::cmp::Ordering::Greater) {
            return None;
        }
        augmented.swap(column, pivot_row);
        eliminate_below(&mut augmented, column);
    }

    let solution_scaled: [f64; SIZE] = back_substitute(&augmented);
    // Возвращаемся из масштабированных переменных в исходные.
    let mut solution = [0.0; SIZE];
    for index in 0..SIZE {
        solution[index] = solution_scaled[index] * scale[index];
        if !solution[index].is_finite() {
            return None;
        }
    }
    Some(solution)
}

/// `scale[i] = 1/√N[i][i]`: после `D·N·D` диагональ равна 1.
fn diagonal_scale<const SIZE: usize>(matrix: &[[f64; SIZE]; SIZE]) -> Option<[f64; SIZE]> {
    let mut scale = [0.0; SIZE];
    for index in 0..SIZE {
        let diagonal = matrix[index][index];
        if diagonal.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) || !diagonal.is_finite() {
            return None;
        }
        scale[index] = 1.0 / diagonal.sqrt();
    }
    Some(scale)
}

/// Расширенная матрица `[D·N·D | D·b]`.
fn scaled_augmented<const SIZE: usize>(
    matrix: &[[f64; SIZE]; SIZE],
    rhs: &[f64; SIZE],
    scale: &[f64; SIZE],
) -> Vec<Vec<f64>> {
    (0..SIZE)
        .map(|row| {
            let mut augmented_row: Vec<f64> = (0..SIZE)
                .map(|column| matrix[row][column] * scale[row] * scale[column])
                .collect();
            augmented_row.push(rhs[row] * scale[row]);
            augmented_row
        })
        .collect()
}

/// Строка с наибольшим по модулю элементом в столбце (начиная с диагонали).
fn best_pivot_row(augmented: &[Vec<f64>], column: usize) -> usize {
    let mut best_row = column;
    for row in column + 1..augmented.len() {
        if augmented[row][column].abs() > augmented[best_row][column].abs() {
            best_row = row;
        }
    }
    best_row
}

/// Обнуляет столбец `column` под диагональю.
fn eliminate_below(augmented: &mut [Vec<f64>], column: usize) {
    let pivot_row = augmented[column].clone();
    for row in augmented.iter_mut().skip(column + 1) {
        let factor = row[column] / pivot_row[column];
        for (cell, pivot_cell) in row.iter_mut().zip(&pivot_row).skip(column) {
            *cell -= factor * pivot_cell;
        }
    }
}

/// Обратный ход по верхнетреугольной расширенной матрице.
fn back_substitute<const SIZE: usize>(augmented: &[Vec<f64>]) -> [f64; SIZE] {
    let mut solution = [0.0; SIZE];
    for row in (0..SIZE).rev() {
        let already_known: f64 = (row + 1..SIZE)
            .map(|column| augmented[row][column] * solution[column])
            .sum();
        solution[row] = (augmented[row][SIZE] - already_known) / augmented[row][row];
    }
    solution
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_solution_is_returned_for_badly_scaled_normal_equations() {
        // N = Aᵀ·A для столбцов разного масштаба (1 и 1000): без масштабирования по диагонали
        // точность упала бы; решение x = (2, −0,5, 0,001) обязано вернуться.
        let matrix = [[4.0, 2.0, 1000.0], [2.0, 5.0, 2000.0], [1000.0, 2000.0, 3.0e6]];
        let expected = [2.0, -0.5, 0.001];
        let rhs: [f64; 3] = std::array::from_fn(|row| (0..3).map(|k| matrix[row][k] * expected[k]).sum());
        let solved = solve_normal_equations(&matrix, &rhs).expect("система не вырождена");
        for (found, wanted) in solved.iter().zip(expected) {
            assert!((found - wanted).abs() < 1e-9 * wanted.abs().max(1.0), "{solved:?}");
        }
    }

    #[test]
    fn singular_or_non_finite_system_is_reported_not_guessed() {
        let collinear = [[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [3.0, 6.0, 9.0]];
        assert_eq!(solve_normal_equations(&collinear, &[1.0, 2.0, 3.0]), None);
        let with_nan = [[1.0, 0.0], [0.0, f64::NAN]];
        assert_eq!(solve_normal_equations(&with_nan, &[1.0, 1.0]), None);
        let zero_diagonal = [[0.0, 0.0], [0.0, 1.0]];
        assert_eq!(solve_normal_equations(&zero_diagonal, &[0.0, 1.0]), None);
    }
}
