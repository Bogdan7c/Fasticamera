//! Размытие окном через префиксные суммы (summed-area table): стоимость не зависит от радиуса.
//!
//! Кадр 12 Мп — это 3 млн квадратов 2×2; наивное окно 17×17 стоило бы сотен операций на точку.
//! Суммы ведём в `f64`: значения ≈ 1, точек миллионы — в `f32` потеряли бы младшие разряды.

/// Таблица префиксных сумм: `sums[(y)*(w+1)+x]` — сумма значений в прямоугольнике [0,x)×[0,y).
pub(crate) struct SummedAreaTable {
    width: usize,
    sums: Vec<f64>,
}

impl SummedAreaTable {
    /// Строит таблицу по плоскости `values` размером `width × height`.
    pub(crate) fn new(values: &[f32], width: usize, height: usize) -> Self {
        debug_assert_eq!(values.len(), width * height);
        let stride = width + 1;
        let mut sums = vec![0.0_f64; stride * (height + 1)];
        for y in 0..height {
            // Бегущая сумма строки снижает накопление ошибки по сравнению с 4-членной формулой.
            let mut row_running_sum = 0.0_f64;
            for x in 0..width {
                row_running_sum += f64::from(values[y * width + x]);
                sums[(y + 1) * stride + x + 1] = sums[y * stride + x + 1] + row_running_sum;
            }
        }
        Self { width, sums }
    }

    /// Сумма по прямоугольнику [x_start, x_end) × [y_start, y_end).
    fn window_sum(&self, x_start: usize, y_start: usize, x_end: usize, y_end: usize) -> f64 {
        let stride = self.width + 1;
        self.sums[y_end * stride + x_end] - self.sums[y_start * stride + x_end] - self.sums[y_end * stride + x_start]
            + self.sums[y_start * stride + x_start]
    }
}

/// Среднее по квадратному окну радиуса `radius` (сторона 2·radius+1) вокруг каждой точки.
/// У границ окно усекается по кадру, среднее берётся по реально попавшим точкам — края
/// не темнеют и не «подтягиваются» нулями.
pub(crate) fn box_mean(values: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    let table = SummedAreaTable::new(values, width, height);
    let mut means = Vec::with_capacity(values.len());
    for y in 0..height {
        let y_start = y.saturating_sub(radius);
        let y_end = (y + radius + 1).min(height);
        for x in 0..width {
            let x_start = x.saturating_sub(radius);
            let x_end = (x + radius + 1).min(width);
            let area = ((x_end - x_start) * (y_end - y_start)) as f64;
            means.push((table.window_sum(x_start, y_start, x_end, y_end) / area) as f32);
        }
    }
    means
}

/// Высокочастотная часть: значение минус среднее по окну. Это «мелкие детали»: всё, что
/// меньше окна, остаётся, плавные переходы вычитаются.
pub(crate) fn high_pass(values: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    let low_pass = box_mean(values, width, height, radius);
    values.iter().zip(&low_pass).map(|(value, low)| value - low).collect()
}

#[cfg(test)]
#[path = "integral_tests.rs"]
mod tests;
