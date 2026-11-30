//! Матрица 3×3 по строкам и её произведение — одно на весь crate (повороты гироскопа, гомографии
//! переноса, проверка осей).

/// Матрица 3×3 по строкам.
pub type Matrix3 = [[f64; 3]; 3];

/// Произведение матриц `left · right`.
pub fn multiply(left: &Matrix3, right: &Matrix3) -> Matrix3 {
    let mut product = [[0.0; 3]; 3];
    for (row, product_row) in product.iter_mut().enumerate() {
        for (column, cell) in product_row.iter_mut().enumerate() {
            *cell = (0..3).map(|k| left[row][k] * right[k][column]).sum();
        }
    }
    product
}
