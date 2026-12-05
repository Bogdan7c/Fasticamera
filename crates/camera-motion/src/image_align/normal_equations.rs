//! Нормальные уравнения общей поправки по плиткам и неопределённость найденной поправки.
//!
//! Параметры поправки в нормированных координатах кадра: `[a11, a12, tx, a21, a22, ty, g, h]`
//! (у аффинной модели `g = h = 0`, решается левый верхний блок 6×6). Строки одной плитки (вывод — в
//! шапке `global_fit`):
//! `δx = a11·x + a12·y + tx − g·x·x_ref − h·y·x_ref`, `δy = a21·x + a22·y + ty − g·x·y_ref − h·y·y_ref`.
//!
//! Неопределённость. Взвешенный МНК даёт ковариацию параметров `s²·N⁻¹`, где `N = Σ w·φφᵀ`, а
//! `s² = Σ w·|r|² / (2n − p)` — несмещённая дисперсия остатка на ось. Отсюда ошибка поправки в любой
//! точке кадра: `√(s²·(φxᵀN⁻¹φx + φyᵀN⁻¹φy))`. Именно она — «ожидаемая ошибка переноса в точке»,
//! а не разброс одной плитки (тот в √n раз больше: на штативе основной разброс плитки 0,63 px при
//! настоящей ошибке у центра 0,20 px, замер сессии denoise 04).

use super::global_fit::{CorrectionModel, FrameNormalization, PixelCorrection, TileObservation};
use super::linear_solve::solve_normal_equations;
use crate::transform::TargetToReference;
use crate::units::BufferPoint;

/// Число параметров полной модели (гомографии).
const FULL_PARAMETERS: usize = 8;
/// Число параметров аффинной модели.
const AFFINE_PARAMETERS: usize = 6;
/// Число параметров модели чистого переноса `(tx, ty)`.
const TRANSLATION_PARAMETERS: usize = 2;
/// Индексы `tx` и `ty` в векторе параметров `[a11, a12, tx, a21, a22, ty, g, h]`.
const TRANSLATION_INDICES: [usize; TRANSLATION_PARAMETERS] = [2, 5];

/// Суммы `N = Σ w·φφᵀ` и `b = Σ w·φ·δ` по плиткам (в нормированных координатах).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct NormalEquations {
    matrix: [[f64; FULL_PARAMETERS]; FULL_PARAMETERS],
    rhs: [f64; FULL_PARAMETERS],
}

/// Строки якобиана одной плитки по осям `x` и `y` в нормированных координатах.
fn observation_rows(x: f64, y: f64, ref_x: f64, ref_y: f64) -> [[f64; FULL_PARAMETERS]; 2] {
    [
        [x, y, 1.0, 0.0, 0.0, 0.0, -x * ref_x, -y * ref_x],
        [0.0, 0.0, 0.0, x, y, 1.0, -x * ref_y, -y * ref_y],
    ]
}

impl NormalEquations {
    /// Пустые суммы.
    pub(super) fn new() -> Self {
        Self {
            matrix: [[0.0; FULL_PARAMETERS]; FULL_PARAMETERS],
            rhs: [0.0; FULL_PARAMETERS],
        }
    }

    /// Собирает суммы по парам «наблюдение, вес» (нулевые веса можно не передавать вовсе).
    pub(super) fn accumulate<'a>(
        observations: impl IntoIterator<Item = (&'a TileObservation, f64)>,
        frame: FrameNormalization,
    ) -> Self {
        let mut equations = Self::new();
        for (observation, weight) in observations {
            equations.add(observation, weight, frame);
        }
        equations
    }

    /// Добавляет одну плитку с весом `weight`.
    fn add(&mut self, observation: &TileObservation, weight: f64, frame: FrameNormalization) {
        let (x, y) = frame.normalize(observation.reference_point);
        let (dx, dy) = (
            observation.displacement.0 / frame.half_extent_px,
            observation.displacement.1 / frame.half_extent_px,
        );
        let rows = observation_rows(x, y, x + dx, y + dy);
        for (row, target) in rows.iter().zip([dx, dy]) {
            for i in 0..FULL_PARAMETERS {
                self.rhs[i] += weight * row[i] * target;
                for j in 0..FULL_PARAMETERS {
                    self.matrix[i][j] += weight * row[i] * row[j];
                }
            }
        }
    }

    /// Решение для модели `model`; `None` — система вырождена.
    pub(super) fn solve(&self, model: CorrectionModel, frame: FrameNormalization) -> Option<PixelCorrection> {
        let parameters = self.solve_parameters(model)?;
        let [a11, a12, tx, a21, a22, ty, g, h] = parameters;
        let normalized = TargetToReference {
            matrix: [[1.0 + a11, a12, tx], [a21, 1.0 + a22, ty], [g, h, 1.0]],
        };
        // Пиксели → нормированные → поправка → пиксели: точная матрица, без линеаризации.
        let transform = frame
            .pixels_to_normalized()
            .then(&normalized)
            .then(&frame.normalized_to_pixels());
        Some(PixelCorrection::from_transform(transform))
    }

    /// Параметры модели (у аффинной — с нулями на месте `g, h`).
    fn solve_parameters(&self, model: CorrectionModel) -> Option<[f64; FULL_PARAMETERS]> {
        self.solve_for(model, &self.rhs)
    }

    /// `N⁻¹·vector` в подпространстве параметров модели (остальные компоненты — нули).
    fn solve_for(&self, model: CorrectionModel, vector: &[f64; FULL_PARAMETERS]) -> Option<[f64; FULL_PARAMETERS]> {
        match model {
            CorrectionModel::Perspective => solve_normal_equations(&self.matrix, vector),
            CorrectionModel::Affine => {
                let mut small = [[0.0; AFFINE_PARAMETERS]; AFFINE_PARAMETERS];
                for (small_row, full_row) in small.iter_mut().zip(&self.matrix) {
                    small_row.copy_from_slice(&full_row[..AFFINE_PARAMETERS]);
                }
                let mut small_vector = [0.0; AFFINE_PARAMETERS];
                small_vector.copy_from_slice(&vector[..AFFINE_PARAMETERS]);
                let solved = solve_normal_equations(&small, &small_vector)?;
                let mut full = [0.0; FULL_PARAMETERS];
                full[..AFFINE_PARAMETERS].copy_from_slice(&solved);
                Some(full)
            }
            CorrectionModel::Translation => {
                // Подпространство 2×2 параметров `(tx, ty)` в нормированных координатах кадра.
                let [ix, iy] = TRANSLATION_INDICES;
                let small = [
                    [self.matrix[ix][ix], self.matrix[ix][iy]],
                    [self.matrix[iy][ix], self.matrix[iy][iy]],
                ];
                let small_vector = [vector[ix], vector[iy]];
                let solved = solve_normal_equations(&small, &small_vector)?;
                let mut full = [0.0; FULL_PARAMETERS];
                full[ix] = solved[0];
                full[iy] = solved[1];
                Some(full)
            }
        }
    }

    /// `φᵀN⁻¹φ` для строк поправки в точке `reference_point` (сумма по двум осям), в нормированных
    /// координатах; `None` — система вырождена.
    fn prediction_leverage(
        &self,
        model: CorrectionModel,
        frame: FrameNormalization,
        reference_point: BufferPoint,
    ) -> Option<f64> {
        let (x, y) = frame.normalize(reference_point);
        let mut leverage = 0.0;
        for row in observation_rows(x, y, x, y) {
            let solved = self.solve_for(model, &row)?;
            leverage += row.iter().zip(&solved).map(|(left, right)| left * right).sum::<f64>();
        }
        Some(leverage)
    }
}

/// Неопределённость найденной поправки (см. шапку файла).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CorrectionUncertainty {
    equations: NormalEquations,
    model: CorrectionModel,
    frame: FrameNormalization,
    /// Несмещённая взвешенная дисперсия остатка на ось, пиксели буфера в квадрате.
    residual_variance_per_axis_px2: f64,
}

impl CorrectionUncertainty {
    /// Собирает неопределённость по плиткам, на которых подгонялась поправка.
    ///
    /// `residuals_px` — длины векторов остатка этих плиток, `weights` — их веса в подгонке. Если степеней
    /// свободы нет (плиток не больше `p/2`), дисперсия берётся по шумовому полу `noise_floor_px`.
    pub(super) fn new(
        fitted: &[(&TileObservation, f64)],
        residuals_px: &[f64],
        model: CorrectionModel,
        frame: FrameNormalization,
        noise_floor_px: f64,
    ) -> Self {
        let equations = NormalEquations::accumulate(fitted.iter().copied(), frame);
        let free_degrees = 2.0 * fitted.len() as f64 - model.parameter_count() as f64;
        let weighted_squares: f64 = fitted
            .iter()
            .zip(residuals_px)
            .map(|(&(_, weight), residual)| weight * residual * residual)
            .sum();
        // Пол вектора на ось: пол / √2 в квадрате.
        let floor_per_axis = 0.5 * noise_floor_px * noise_floor_px;
        let residual_variance_per_axis_px2 = if free_degrees >= 1.0 {
            (weighted_squares / free_degrees).max(floor_per_axis)
        } else {
            floor_per_axis
        };
        Self {
            equations,
            model,
            frame,
            residual_variance_per_axis_px2,
        }
    }

    /// Ожидаемая ошибка поправки (длина вектора, пиксели буфера) в точке опорного кадра; `None` —
    /// система вырождена.
    pub(super) fn standard_error_px_at(&self, reference_point: BufferPoint) -> Option<f64> {
        let leverage = self
            .equations
            .prediction_leverage(self.model, self.frame, reference_point)?;
        // Нормальные уравнения собраны в нормированных координатах, а веса — относительные: дисперсия
        // параметров `s²·N⁻¹`, где `s²` уже в пикселях; перевод `φ` в пиксели сокращается с `δ/масштаб`.
        let variance = self.residual_variance_per_axis_px2 * leverage;
        (variance.is_finite() && variance >= 0.0).then(|| variance.sqrt())
    }
}
