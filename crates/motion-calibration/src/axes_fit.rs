//! Оси и фокус: МНК «поворот в осях УСТРОЙСТВА → сдвиг центра кадра по картинке» (матрица 2×3)
//! против матрицы, которую ожидает `GyroAxes::derived` при фокусе профиля.
//!
//! Ожидаемая матрица из модели точечной камеры: поворот камеры `r` (оси камеры) двигает центр на
//! `(f·r_y, −f·r_x)`, а `r = M·θ`, где `M` — `GyroAxes`. Поэтому
//! `A_ожид = f·[[M₁₀, M₁₁, M₁₂], [−M₀₀, −M₀₁, −M₀₂]]`.
//! Вывод об осях и фокусе строится по столбцам x и y (поворот вокруг оси камеры центр не двигает).
//! Сравнение даёт: эффективный фокус (масштаб ожидаемой матрицы, лучше всего ложащийся на
//! измеренную) и ошибку осей/знаков (насколько измеренная матрица не похожа на масштабированную ожидаемую).

use camera_motion::CameraGeometry;
use serde::Serialize;

use crate::linalg::fit_linear_3;
use crate::probes::Shift;
use crate::settings::MeasureSettings;

/// Одно наблюдение: поворот между кадрами (оси устройства, рад) и сдвиг центра по картинке.
#[derive(Debug, Clone, Copy)]
pub struct AxesObservation {
    pub rotation_device_rad: [f64; 3],
    pub image_center: Shift,
}

/// Вывод по осям.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AxesVerdict {
    /// Оси и знаки совпадают с ожидаемыми, фокус в допуске.
    Consistent,
    /// Оси совпадают, но эффективный фокус отличается от профиля больше допуска.
    FocalOff,
    /// Измеренная матрица не похожа на ожидаемую: ошибка знака или перепутанные оси.
    AxesMismatch,
}

/// Результат подгонки.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AxesFit {
    pub pairs_used: usize,
    /// Измеренная матрица 2×3 (px на радиан): строки — сдвиг по x и y буфера.
    pub measured: [[f64; 3]; 2],
    /// Ожидаемая матрица по профилю.
    pub expected: [[f64; 3]; 2],
    /// Эффективный фокус, px буфера: `f · масштаб`.
    pub effective_focal_px: f64,
    /// Эффективный фокус / фокус профиля (1 — совпадает).
    pub focal_ratio: f64,
    /// Остаток подгонки к масштабированной ожидаемой матрице, доля нормы измеренной.
    pub relative_misfit: f64,
    pub verdict: AxesVerdict,
}

/// Подгонку выполнить нельзя.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AxesNotFitted {
    pub reason: String,
}

/// Ожидаемая матрица сдвига центра по профилю.
pub fn expected_matrix(geometry: &CameraGeometry) -> [[f64; 3]; 2] {
    let axes = geometry.gyro_axes().matrix();
    let focal = geometry.focal_px();
    [
        std::array::from_fn(|column| focal * axes[1][column]),
        std::array::from_fn(|column| -focal * axes[0][column]),
    ]
}

/// Столбцы матрицы, по которым поворот виден в сдвиге ЦЕНТРА кадра: x и y устройства. Вращение
/// вокруг оси камеры (z) центр не двигает, поэтому его столбец ожидаем нулевым и в вывод об осях и
/// фокусе не идёт (иначе он подгонялся бы под шум второго порядка).
const OBSERVABLE_COLUMNS: usize = 2;

fn observable(matrix: &[[f64; 3]; 2]) -> impl Iterator<Item = f64> + '_ {
    matrix.iter().flat_map(|row| row[..OBSERVABLE_COLUMNS].iter().copied())
}

fn frobenius(matrix: &[[f64; 3]; 2]) -> f64 {
    observable(matrix).map(|value| value * value).sum::<f64>().sqrt()
}

/// Подгоняет оси и фокус по наблюдениям.
pub fn fit_axes(
    observations: &[AxesObservation],
    geometry: &CameraGeometry,
    settings: &MeasureSettings,
) -> Result<AxesFit, AxesNotFitted> {
    if observations.len() < settings.min_pairs_for_fit {
        return Err(AxesNotFitted {
            reason: format!(
                "годных пар {}, нужно не меньше {}",
                observations.len(),
                settings.min_pairs_for_fit
            ),
        });
    }
    let rows_of = |select: fn(&Shift) -> f64| -> Vec<([f64; 3], f64)> {
        observations
            .iter()
            .map(|observation| (observation.rotation_device_rad, select(&observation.image_center)))
            .collect()
    };
    let (Some(row_x), Some(row_y)) = (
        fit_linear_3(&rows_of(|shift| shift.x), settings.axes_ridge_fraction),
        fit_linear_3(&rows_of(|shift| shift.y), settings.axes_ridge_fraction),
    ) else {
        return Err(AxesNotFitted {
            reason: "нормальные уравнения вырождены: поворотов не было".to_owned(),
        });
    };
    let measured = [row_x, row_y];
    let expected = expected_matrix(geometry);
    let overlap: f64 = observable(&measured)
        .zip(observable(&expected))
        .map(|(m, e)| m * e)
        .sum();
    let expected_energy = frobenius(&expected).powi(2);
    let measured_norm = frobenius(&measured);
    if expected_energy <= 0.0 || measured_norm <= 0.0 {
        return Err(AxesNotFitted {
            reason: "измеренная матрица нулевая: картинка не двигалась".to_owned(),
        });
    }
    let focal_ratio = overlap / expected_energy;
    let mut residual = measured;
    for (row, expected_row) in residual.iter_mut().zip(&expected) {
        for (value, expected_value) in row.iter_mut().zip(expected_row) {
            *value -= focal_ratio * expected_value;
        }
    }
    let relative_misfit = frobenius(&residual) / measured_norm;
    let verdict = if focal_ratio <= 0.0 || relative_misfit > settings.axes_misfit_tolerance {
        AxesVerdict::AxesMismatch
    } else if (focal_ratio - 1.0).abs() > settings.focal_tolerance {
        AxesVerdict::FocalOff
    } else {
        AxesVerdict::Consistent
    };
    Ok(AxesFit {
        pairs_used: observations.len(),
        measured,
        expected,
        effective_focal_px: geometry.focal_px() * focal_ratio,
        focal_ratio,
        relative_misfit,
        verdict,
    })
}

#[cfg(test)]
#[path = "axes_fit_tests.rs"]
mod axes_fit_tests;
