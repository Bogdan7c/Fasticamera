//! Перекос затвора: на какие полосы режем кадр и как свести повороты полос в одну поправку.
//!
//! # Модель
//! Строка кадра `y` экспонируется в своё время (`FrameTiming::row_mid_exposure_nanos`), а камера
//! в это время смотрит по-разному. Для полосы с серединой `y_k` поворот считается между временем
//! строки `y_k` опорного кадра и временем той же строки цели: допущение «точка остаётся в той же
//! строке» верно с точностью до самого смещения (десятки строк из 3072 — разница времён строки
//! порядка микросекунд, ею пренебрегаем). На быстрой панораме это уже не так: ошибка
//! `(f·ω)²·перекос·Δt/строк` ≈ 0,7 px при 43°/с на основной (f≈2866, перекос 13,66 мс, Δt 33 мс).
//!
//! # Где одна гомография на кадр ошибается
//! Если угловая скорость за время считывания (десятки мс) меняется на `Δω`, то поворот между
//! кадрами разный вверху и внизу: разница ≈ `Δω · перекос`. При `Δω ≈ 0,1 рад/с` и перекосе
//! 20 мс это 2 мрад ≈ 3 px при f ≈ 1651. Постоянная скорость ошибки не даёт (перекос у обоих
//! кадров одинаков и сокращается). Остаток после линейной по `y` поправки — кривизна ускорения,
//! на порядок меньше.

use crate::transform::TargetToReference;
use crate::units::BufferPoint;

/// Строки середин `count` равных полос по высоте `rows` (для одной полосы — средняя строка).
pub fn band_center_rows(rows: u32, count: u32) -> Vec<f64> {
    let band_height = f64::from(rows) / f64::from(count);
    (0..count).map(|band| (f64::from(band) + 0.5) * band_height).collect()
}

/// Смещение, которое надо добавить к переносу «средней» гомографии в точке с координатой `y`
/// опорного кадра, чтобы он совпал с переносом полосы.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowShiftSample {
    /// Строка опорного кадра, где мерялось смещение.
    pub reference_row: f64,
    pub shift_x: f64,
    pub shift_y: f64,
}

/// Подбирает аффинную поправку «сдвиг линейно зависит от строки» методом наименьших квадратов
/// и возвращает её как перенос в координатах опорного кадра (для `TargetToReference::then`).
/// Одна точка или одинаковые строки — прямой подгонки нет, поправка чистый средний сдвиг.
pub fn fit_row_shift_correction(samples: &[RowShiftSample]) -> TargetToReference {
    let count = samples.len() as f64;
    if samples.is_empty() {
        return TargetToReference::IDENTITY;
    }
    let mean_row = samples.iter().map(|sample| sample.reference_row).sum::<f64>() / count;
    let spread: f64 = samples
        .iter()
        .map(|sample| (sample.reference_row - mean_row).powi(2))
        .sum();
    let line = |value_of: fn(&RowShiftSample) -> f64| {
        let mean_value = samples.iter().map(value_of).sum::<f64>() / count;
        // Нулевой разброс строк (одна полоса) — наклон неопределён, берём нулевой.
        let slope = if spread > 0.0 {
            samples
                .iter()
                .map(|s| (s.reference_row - mean_row) * (value_of(s) - mean_value))
                .sum::<f64>()
                / spread
        } else {
            0.0
        };
        (slope, mean_value - slope * mean_row)
    };
    let (slope_x, offset_x) = line(|sample| sample.shift_x);
    let (slope_y, offset_y) = line(|sample| sample.shift_y);
    // x' = x + offset_x + slope_x·y;  y' = (1 + slope_y)·y + offset_y.
    TargetToReference {
        matrix: [
            [1.0, slope_x, offset_x],
            [0.0, 1.0 + slope_y, offset_y],
            [0.0, 0.0, 1.0],
        ],
    }
}

/// Строит смещение полосы относительно средней гомографии в точке `(x, band_row)` цели.
pub fn band_shift_sample(center: &TargetToReference, band: &TargetToReference, point: BufferPoint) -> RowShiftSample {
    let by_center = center.map(point);
    let by_band = band.map(point);
    RowShiftSample {
        reference_row: by_center.y,
        shift_x: by_band.x - by_center.x,
        shift_y: by_band.y - by_center.y,
    }
}
