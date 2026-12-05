//! Общая поправка по плиткам и отбор выбросов.
//!
//! Каждая годная плитка говорит: «точка `q` (по подсказке) на самом деле в `q + δ`». Ищем малую
//! гомографию `C` в координатах опорного кадра (итог `подсказка.then(C)` — точная матрица 3×3).
//!
//! Модель. Подсказка гироскопа ошибается в повороте, а ошибка поворота — это гомография с
//! перспективными членами (`Δx ≈ fθ(1 + (x/f)²)`): чисто аффинная поправка их не убирает, и у края кадра
//! остаётся около десятой доли ошибки подсказки. Поэтому основная модель — гомография с 8 параметрами:
//! аффинные 6 (`a11, a12, tx, a21, a22, ty`) и два перспективных `g, h`. Подгонка линейная (в духе DLT):
//! из `x_ref·(1 + g·x + h·y) = (1+a11)·x + a12·y + tx` следует
//! `δx = a11·x + a12·y + tx − g·x·x_ref − h·y·x_ref` (и так же по y), где `x_ref` — измеренная опорная
//! координата. Координаты центрированы по кадру и нормированы на половину его размера (обусловленность);
//! суммы и решение — в `normal_equations`.
//! Остатки считаются геометрически — расстоянием между измеренной и предсказанной опорной точкой.
//! Если согласных плиток мало для 8 параметров, честно откатываемся на аффинную модель (6 параметров);
//! какая модель применена — в `RobustFit::model`, от неё зависит поправка на степени свободы.
//!
//! Устойчивость. Старт — полный перебор троек плиток (RANSAC без случайности): каждая тройка не на одной
//! прямой даёт точную аффинную поправку, выигрывает та, под которую подходит больше всего плиток
//! (остаток меньше порога), при равенстве — с меньшей суммой усечённых остатков. Почему не «медиана
//! сдвигов + порог»: при крене кадра дальние плитки сдвинуты на десятки пикселей, и старт «перенос по
//! медиане» отсекал их порогом в полтора пикселя ещё до того, как поворот найден. Перебор троек
//! не зависит от размера сдвигов и от доли выбросов. Дальше — фиксированное число итераций с весами
//! Тьюки, затем плитки с остатком ≥ порога объявляются выбросами, а ответ пересчитывается по согласным
//! обычным взвешенным МНК. Согласными в ответе называются ровно те плитки, по которым посчитан итог:
//! на них и поправка на степени свободы, и неопределённость. Веса плиток — их уверенность (информация
//! текстуры).

use crate::transform::TargetToReference;
use crate::units::BufferPoint;

use super::normal_equations::{CorrectionUncertainty, NormalEquations};

/// Итераций взвешивания Тьюки. Плиток десятки, итерации дешёвые; число фиксировано, как на GPU.
const IRLS_ITERATIONS: usize = 10;

/// Сколько раз самое большее пересчитывается итог «по согласным», если после пересчёта набор
/// согласных сменился. Обычно хватает одного; предел — чтобы набор не «качался» бесконечно.
const FINAL_REFIT_ROUNDS: usize = 3;

/// Наименьшее число плиток для самого начального (аффинного) перебора: 3 точки не на одной прямой.
pub(super) const MIN_FIT_POINTS: usize = 3;

/// Показание одной плитки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TileObservation {
    /// Где плитка по подсказке в опорном кадре (пиксели буфера).
    pub reference_point: BufferPoint,
    /// Найденная поправка поверх подсказки (пиксели буфера).
    pub displacement: (f64, f64),
    /// Уверенность плитки (вес в МНК), больше нуля.
    pub weight: f64,
}

/// Центр и масштаб нормировки координат кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct FrameNormalization {
    /// Центр кадра, пиксели буфера.
    pub center: BufferPoint,
    /// Половина большей стороны кадра, пиксели буфера.
    pub half_extent_px: f64,
}

impl FrameNormalization {
    pub(super) fn normalize(&self, point: BufferPoint) -> (f64, f64) {
        (
            (point.x - self.center.x) / self.half_extent_px,
            (point.y - self.center.y) / self.half_extent_px,
        )
    }

    /// Матрица «нормированные координаты → пиксели».
    pub(super) fn normalized_to_pixels(&self) -> TargetToReference {
        let s = self.half_extent_px;
        TargetToReference {
            matrix: [[s, 0.0, self.center.x], [0.0, s, self.center.y], [0.0, 0.0, 1.0]],
        }
    }

    /// Матрица «пиксели → нормированные координаты».
    pub(super) fn pixels_to_normalized(&self) -> TargetToReference {
        let s = self.half_extent_px;
        TargetToReference {
            matrix: [
                [1.0 / s, 0.0, -self.center.x / s],
                [0.0, 1.0 / s, -self.center.y / s],
                [0.0, 0.0, 1.0],
            ],
        }
    }
}

/// Модель поправки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CorrectionModel {
    /// 2 параметра: чистый перенос (tx, ty) для сцен с узкой полосой фактуры.
    Translation,
    /// 6 параметров: перенос, поворот, масштаб, перекос.
    Affine,
    /// 8 параметров: аффинные и два перспективных.
    Perspective,
}

impl CorrectionModel {
    pub(super) fn parameter_count(self) -> usize {
        match self {
            Self::Translation => 2,
            Self::Affine => 6,
            Self::Perspective => 8,
        }
    }
}

/// Поправка в пикселях буфера: «точка по подсказке → точка в опорном кадре».
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PixelCorrection {
    transform: TargetToReference,
}

impl PixelCorrection {
    /// Поправки нет: опорная точка совпадает с точкой по подсказке (нужна тестам).
    #[cfg(test)]
    pub(super) const IDENTITY: Self = Self {
        transform: TargetToReference::IDENTITY,
    };

    pub(super) fn from_transform(transform: TargetToReference) -> Self {
        Self { transform }
    }

    /// Сдвиг, который поправка даёт точке `reference_point`.
    pub(super) fn displacement_at(&self, reference_point: BufferPoint) -> (f64, f64) {
        self.transform.displacement_at(reference_point)
    }

    /// Поправка матрицей 3×3 в координатах опорного кадра.
    pub(super) fn as_transform(&self) -> TargetToReference {
        self.transform
    }
}

/// Итог подгонки.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RobustFit {
    pub correction: PixelCorrection,
    /// Какая модель применена в итоге.
    pub model: CorrectionModel,
    /// Остаток каждой плитки (в порядке входа) от итоговой поправки, пиксели буфера.
    pub residuals_px: Vec<f64>,
    /// Посчитан ли итог по этой плитке (она «согласная»).
    pub is_inlier: Vec<bool>,
    /// Неопределённость итога (по согласным плиткам и их весам).
    pub uncertainty: CorrectionUncertainty,
}

/// Правило выбора модели поправки по данным.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ModelSelection {
    /// Меньше стольких согласных плиток гомография не пробуется вовсе.
    pub min_perspective_inliers: usize,
    /// Во сколько раз гомография должна «значимо» уменьшить остаток (F-отношение), чтобы её принять.
    pub significance_ratio: f64,
    /// Шумовой пол остатка плитки, пиксели буфера (ниже него остаток — не информация).
    pub noise_floor_px: f64,
}

/// Устойчивая подгонка. `None`, если согласных плиток меньше `MIN_FIT_POINTS` или они лежат на
/// одной прямой. Гомография (8 параметров) используется, когда согласных не меньше
/// `min_perspective_inliers`, иначе — аффинная.
pub(super) fn fit_robust_correction(
    observations: &[TileObservation],
    frame: FrameNormalization,
    outlier_threshold_px: f64,
    selection: ModelSelection,
) -> Option<RobustFit> {
    if observations.len() < MIN_FIT_POINTS {
        return None;
    }
    let start = best_triple_correction(observations, frame, outlier_threshold_px)?;
    let (agreeing, _) = score(&start, observations, outlier_threshold_px);
    let mut model = model_for(agreeing, selection.min_perspective_inliers);
    let mut correction = start;
    for _ in 0..IRLS_ITERATIONS {
        let weighted = observations.iter().map(|observation| {
            let tukey = tukey_weight(residual_px(&correction, observation), outlier_threshold_px);
            (observation, observation.weight * tukey)
        });
        // Все веса обнулились: ни одна плитка не согласна ни с чем — подгонять нечего.
        (correction, model) = fit_weighted_or_affine(NormalEquations::accumulate(weighted, frame), frame, model)?;
    }

    // Итог — обычный МНК по согласным, чтобы выбросы (даже ослабленные Тьюки) не оставили следа. Если
    // после пересчёта согласные сменились, пересчитываем по новому набору (не больше FINAL_REFIT_ROUNDS);
    // каждая пара «поправка, набор» согласована: поправка посчитана ровно по этому набору.
    let mut fitted_set = classify(&correction, observations, outlier_threshold_px);
    if count_kept(&fitted_set) < MIN_FIT_POINTS {
        return None;
    }
    (correction, model) = select_model(observations, frame, &fitted_set, selection)?;
    for _ in 0..FINAL_REFIT_ROUNDS {
        let reclassified = classify(&correction, observations, outlier_threshold_px);
        if reclassified == fitted_set || count_kept(&reclassified) < MIN_FIT_POINTS {
            break;
        }
        fitted_set = reclassified;
        (correction, model) = select_model(observations, frame, &fitted_set, selection)?;
    }

    let residuals_px: Vec<f64> = observations
        .iter()
        .map(|observation| residual_px(&correction, observation))
        .collect();
    let fitted: Vec<(&TileObservation, f64)> = inlier_pairs(observations, &fitted_set).collect();
    let fitted_residuals: Vec<f64> = residuals_px
        .iter()
        .zip(&fitted_set)
        .filter(|&(_, &keep)| keep)
        .map(|(&residual, _)| residual)
        .collect();
    let uncertainty = CorrectionUncertainty::new(&fitted, &fitted_residuals, model, frame, selection.noise_floor_px);
    Some(RobustFit {
        correction,
        model,
        residuals_px,
        is_inlier: fitted_set,
        uncertainty,
    })
}

/// Запасная 2-параметрическая подгонка чистого переноса `(tx, ty)` для сцен с узкой полосой фактуры
/// или 3–5 годными плитками: перебирает сдвиг каждой плитки как кандидата консенсуса, выбирает набор
/// с наибольшим числом согласных и уточняет взвешенным МНК без перекоса углов.
pub(super) fn fit_translation_correction(
    observations: &[TileObservation],
    frame: FrameNormalization,
    outlier_threshold_px: f64,
    selection: ModelSelection,
) -> Option<RobustFit> {
    if observations.is_empty() {
        return None;
    }
    let mut best_candidate: Option<(usize, f64, PixelCorrection)> = None;
    for candidate in observations {
        let (dx, dy) = candidate.displacement;
        let correction = PixelCorrection::from_transform(TargetToReference {
            matrix: [[1.0, 0.0, dx], [0.0, 1.0, dy], [0.0, 0.0, 1.0]],
        });
        let (agreeing, weighted_rss) = score(&correction, observations, outlier_threshold_px);
        let better = match best_candidate {
            None => true,
            Some((best_count, best_rss, _)) => {
                agreeing > best_count || (agreeing == best_count && weighted_rss < best_rss)
            }
        };
        if better {
            best_candidate = Some((agreeing, weighted_rss, correction));
        }
    }
    let (best_count, _, mut correction) = best_candidate?;
    if best_count == 0 {
        return None;
    }
    let mut fitted_set = classify(&correction, observations, outlier_threshold_px);
    correction = NormalEquations::accumulate(inlier_pairs(observations, &fitted_set), frame)
        .solve(CorrectionModel::Translation, frame)?;
    for _ in 0..FINAL_REFIT_ROUNDS {
        let reclassified = classify(&correction, observations, outlier_threshold_px);
        if reclassified == fitted_set || count_kept(&reclassified) == 0 {
            break;
        }
        fitted_set = reclassified;
        correction = NormalEquations::accumulate(inlier_pairs(observations, &fitted_set), frame)
            .solve(CorrectionModel::Translation, frame)?;
    }

    let residuals_px: Vec<f64> = observations
        .iter()
        .map(|observation| residual_px(&correction, observation))
        .collect();
    let fitted: Vec<(&TileObservation, f64)> = inlier_pairs(observations, &fitted_set).collect();
    let fitted_residuals: Vec<f64> = residuals_px
        .iter()
        .zip(&fitted_set)
        .filter(|&(_, &keep)| keep)
        .map(|(&residual, _)| residual)
        .collect();
    let uncertainty = CorrectionUncertainty::new(
        &fitted,
        &fitted_residuals,
        CorrectionModel::Translation,
        frame,
        selection.noise_floor_px,
    );
    Some(RobustFit {
        correction,
        model: CorrectionModel::Translation,
        residuals_px,
        is_inlier: fitted_set,
        uncertainty,
    })
}

/// Сколько плиток отмечено.
fn count_kept(marks: &[bool]) -> usize {
    marks.iter().filter(|&&keep| keep).count()
}

/// Пары «согласная плитка, её вес».
fn inlier_pairs<'a>(
    observations: &'a [TileObservation],
    inliers: &'a [bool],
) -> impl Iterator<Item = (&'a TileObservation, f64)> + Clone + 'a {
    observations
        .iter()
        .zip(inliers)
        .filter(|&(_, &keep)| keep)
        .map(|(observation, _)| (observation, observation.weight))
}

/// Выбор между аффинной (6 параметров) и гомографией (8) по данным согласных плиток `inliers`. Два лишних
/// параметра всегда немного уменьшают остаток, даже когда перспективы нет, а на шумных плитках они
/// «раздувают» ответ у краёв кадра (на штативе — перекос «верх−низ» втрое больше). Поэтому перспектива
/// принимается, только если F-отношение `((RSS_аффинной − RSS_гомографии)/2) / (RSS_гомографии/(2n − 8))`
/// не меньше `significance_ratio`. Знаменатель не ниже шумового пола (иначе почти точная подгонка давала бы
/// бесконечное отношение). Суммы квадратов — геометрические и без весов: это эвристический порог, а не
/// точный критерий (веса плиток различаются до 100 раз, и распределение F здесь лишь ориентир).
fn select_model(
    observations: &[TileObservation],
    frame: FrameNormalization,
    inliers: &[bool],
    selection: ModelSelection,
) -> Option<(PixelCorrection, CorrectionModel)> {
    let inlier_count = count_kept(inliers);
    let equations = NormalEquations::accumulate(inlier_pairs(observations, inliers), frame);
    let affine = equations.solve(CorrectionModel::Affine, frame);
    let perspective = (inlier_count >= selection.min_perspective_inliers)
        .then(|| equations.solve(CorrectionModel::Perspective, frame))
        .flatten();
    let (Some(affine), Some(perspective)) = (affine, perspective) else {
        return affine
            .map(|correction| (correction, CorrectionModel::Affine))
            .or_else(|| perspective.map(|correction| (correction, CorrectionModel::Perspective)));
    };
    let sum_of_squares = |correction: &PixelCorrection| -> f64 {
        inlier_pairs(observations, inliers)
            .map(|(observation, _)| residual_px(correction, observation).powi(2))
            .sum()
    };
    let (rss_affine, rss_perspective) = (sum_of_squares(&affine), sum_of_squares(&perspective));
    // Степеней свободы у гомографии 2n − 8; на ось шумовой пол — пол вектора, делённый на √2.
    let free_degrees = (2 * inlier_count) as f64 - 8.0;
    let noise_variance_per_axis = (rss_perspective / free_degrees).max(0.5 * selection.noise_floor_px.powi(2));
    let f_ratio = 0.5 * (rss_affine - rss_perspective) / noise_variance_per_axis;
    if f_ratio >= selection.significance_ratio {
        Some((perspective, CorrectionModel::Perspective))
    } else {
        Some((affine, CorrectionModel::Affine))
    }
}

fn model_for(agreeing: usize, min_perspective_inliers: usize) -> CorrectionModel {
    if agreeing >= min_perspective_inliers {
        CorrectionModel::Perspective
    } else {
        CorrectionModel::Affine
    }
}

/// Подгонка выбранной моделью; если гомография вырождена — аффинная.
fn fit_weighted_or_affine(
    equations: NormalEquations,
    frame: FrameNormalization,
    model: CorrectionModel,
) -> Option<(PixelCorrection, CorrectionModel)> {
    if model == CorrectionModel::Perspective
        && let Some(correction) = equations.solve(CorrectionModel::Perspective, frame)
    {
        return Some((correction, CorrectionModel::Perspective));
    }
    equations
        .solve(CorrectionModel::Affine, frame)
        .map(|correction| (correction, CorrectionModel::Affine))
}

/// Сколько троек перебираем самое большее; при большем числе плиток берётся равномерная выборка
/// (по шагу, без случайности: результат воспроизводим).
const MAX_TRIPLES: usize = 6000;

/// Наименьшая площадь тройки в долях площади прямоугольника, охватывающего все плитки: тонкие
/// почти-коллинеарные тройки дают поправку, которая на краях кадра «взрывается».
const MIN_TRIPLE_AREA_SHARE: f64 = 0.01;

/// Лучшая поправка по тройкам плиток (см. шапку файла). `None`, если нет ни одной годной тройки.
fn best_triple_correction(
    observations: &[TileObservation],
    frame: FrameNormalization,
    outlier_threshold_px: f64,
) -> Option<PixelCorrection> {
    let count = observations.len();
    let total_triples = count * (count - 1) * (count - 2) / 6;
    let stride = total_triples.div_ceil(MAX_TRIPLES).max(1);
    let min_area = MIN_TRIPLE_AREA_SHARE * bounding_area(observations);

    let mut best: Option<(usize, f64, PixelCorrection)> = None;
    let mut triple_index = 0_usize;
    for first in 0..count {
        for second in first + 1..count {
            for third in second + 1..count {
                triple_index += 1;
                if !(triple_index - 1).is_multiple_of(stride) {
                    continue;
                }
                let triple = [first, second, third];
                if triangle_area(observations, triple) < min_area {
                    continue;
                }
                // Только три плитки тройки, с единичным весом: точная аффинная поправка через них.
                let equations = NormalEquations::accumulate(triple.map(|index| (&observations[index], 1.0)), frame);
                let Some(candidate) = equations.solve(CorrectionModel::Affine, frame) else {
                    continue;
                };
                let (agreeing, truncated_cost) = score(&candidate, observations, outlier_threshold_px);
                let is_better = best.as_ref().is_none_or(|&(best_agreeing, best_cost, _)| {
                    agreeing > best_agreeing || (agreeing == best_agreeing && truncated_cost < best_cost)
                });
                if is_better {
                    best = Some((agreeing, truncated_cost, candidate));
                }
            }
        }
    }
    best.map(|(_, _, correction)| correction)
}

/// Площадь прямоугольника, охватывающего опорные точки всех плиток.
fn bounding_area(observations: &[TileObservation]) -> f64 {
    let (min_x, max_x, min_y, max_y) = observations.iter().fold(
        (f64::MAX, f64::MIN, f64::MAX, f64::MIN),
        |(min_x, max_x, min_y, max_y), observation| {
            let point = observation.reference_point;
            (
                min_x.min(point.x),
                max_x.max(point.x),
                min_y.min(point.y),
                max_y.max(point.y),
            )
        },
    );
    (max_x - min_x) * (max_y - min_y)
}

/// Площадь треугольника из трёх плиток (по их опорным точкам).
fn triangle_area(observations: &[TileObservation], triple: [usize; 3]) -> f64 {
    let [a, b, c] = triple.map(|index| observations[index].reference_point);
    0.5 * ((b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y)).abs()
}

/// Сколько плиток согласны с поправкой и сумма усечённых квадратов остатков (меньше — лучше).
fn score(correction: &PixelCorrection, observations: &[TileObservation], threshold_px: f64) -> (usize, f64) {
    let mut agreeing = 0;
    let mut truncated_cost = 0.0;
    for observation in observations {
        let residual = residual_px(correction, observation);
        if residual < threshold_px {
            agreeing += 1;
        }
        truncated_cost += residual.min(threshold_px).powi(2);
    }
    (agreeing, truncated_cost)
}

/// Остаток плитки от поправки: расстояние между измеренной и предсказанной опорной точкой.
pub(super) fn residual_px(correction: &PixelCorrection, observation: &TileObservation) -> f64 {
    let (predicted_x, predicted_y) = correction.displacement_at(observation.reference_point);
    (observation.displacement.0 - predicted_x).hypot(observation.displacement.1 - predicted_y)
}

/// Вес Тьюки: 1 при нулевом остатке, плавно к 0 на пороге, 0 дальше.
fn tukey_weight(residual: f64, cutoff: f64) -> f64 {
    if residual.partial_cmp(&cutoff) != Some(std::cmp::Ordering::Less) {
        return 0.0;
    }
    let ratio = residual / cutoff;
    (1.0 - ratio * ratio).powi(2)
}

fn classify(correction: &PixelCorrection, observations: &[TileObservation], outlier_threshold_px: f64) -> Vec<bool> {
    observations
        .iter()
        .map(|observation| residual_px(correction, observation) < outlier_threshold_px)
        .collect()
}

#[cfg(test)]
#[path = "global_fit_tests.rs"]
mod global_fit_tests;
